//! Cross-platform native system tray controller for `audioshare-desktop-gui`.
//!
//! Uses `tray-icon` on Windows and macOS (and on Linux when built with the
//! `linux-tray` feature and GTK3/AppIndicator libraries), with a graceful no-op
//! fallback in headless environments and tests.

use std::sync::mpsc;

use audioshare_protocol::wire::StreamPreset;
use eframe::egui;

/// Stable menu item IDs used to map native tray menu events to [`TrayAction`].
pub(crate) const MENU_ID_SHOW: &str = "audioshare.show";
pub(crate) const MENU_ID_HIDE: &str = "audioshare.hide";
pub(crate) const MENU_ID_TOGGLE_MUTE: &str = "audioshare.toggle_mute";
pub(crate) const MENU_ID_TOGGLE_VIRTUAL_SPEAKER: &str = "audioshare.toggle_virtual_speaker";
pub(crate) const MENU_ID_PRESET_BALANCED: &str = "audioshare.preset.balanced";
pub(crate) const MENU_ID_PRESET_GAMING: &str = "audioshare.preset.gaming";
pub(crate) const MENU_ID_PRESET_AUDIOPHILE: &str = "audioshare.preset.audiophile";
pub(crate) const MENU_ID_QUIT: &str = "audioshare.quit";

/// User actions emitted by the native system tray icon or its context menu.
#[cfg_attr(not(any(target_os = "windows", target_os = "macos", feature = "linux-tray", test)), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayAction {
    ShowWindow,
    HideWindow,
    ToggleMute,
    ToggleVirtualSpeaker,
    SetPreset(StreamPreset),
    Quit,
}

#[cfg_attr(not(any(target_os = "windows", target_os = "macos", feature = "linux-tray", test)), allow(dead_code))]
impl TrayAction {
    /// Map a native menu item identifier back to a [`TrayAction`].
    pub(crate) fn from_menu_id(id: &str) -> Option<Self> {
        match id {
            MENU_ID_SHOW => Some(Self::ShowWindow),
            MENU_ID_HIDE => Some(Self::HideWindow),
            MENU_ID_TOGGLE_MUTE => Some(Self::ToggleMute),
            MENU_ID_TOGGLE_VIRTUAL_SPEAKER => Some(Self::ToggleVirtualSpeaker),
            MENU_ID_PRESET_BALANCED => Some(Self::SetPreset(StreamPreset::Balanced)),
            MENU_ID_PRESET_GAMING => Some(Self::SetPreset(StreamPreset::Gaming)),
            MENU_ID_PRESET_AUDIOPHILE => Some(Self::SetPreset(StreamPreset::Audiophile)),
            MENU_ID_QUIT => Some(Self::Quit),
            _ => None,
        }
    }

    /// Return the stable menu item identifier for this action.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn menu_id(self) -> &'static str {
        match self {
            Self::ShowWindow => MENU_ID_SHOW,
            Self::HideWindow => MENU_ID_HIDE,
            Self::ToggleMute => MENU_ID_TOGGLE_MUTE,
            Self::ToggleVirtualSpeaker => MENU_ID_TOGGLE_VIRTUAL_SPEAKER,
            Self::SetPreset(StreamPreset::Balanced) => MENU_ID_PRESET_BALANCED,
            Self::SetPreset(StreamPreset::Gaming) => MENU_ID_PRESET_GAMING,
            Self::SetPreset(StreamPreset::Audiophile) => MENU_ID_PRESET_AUDIOPHILE,
            Self::Quit => MENU_ID_QUIT,
        }
    }
}

/// Snapshot of desktop app state mirrored into the tray tooltip and context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TraySnapshot {
    pub(crate) host_running: bool,
    pub(crate) muted: bool,
    pub(crate) virtual_speaker_active: bool,
    pub(crate) virtual_speaker_paused: bool,
    pub(crate) active_preset: StreamPreset,
    pub(crate) connected_peers: usize,
}

impl Default for TraySnapshot {
    fn default() -> Self {
        Self {
            host_running: false,
            muted: false,
            virtual_speaker_active: false,
            virtual_speaker_paused: false,
            active_preset: StreamPreset::Balanced,
            connected_peers: 0,
        }
    }
}

#[cfg_attr(not(any(target_os = "windows", target_os = "macos", feature = "linux-tray", test)), allow(dead_code))]
impl TraySnapshot {
    /// Human-readable tray hover tooltip.
    pub(crate) fn tooltip(&self) -> String {
        let state = if self.host_running {
            let peers = if self.connected_peers == 1 {
                "1 peer".to_string()
            } else {
                format!("{} peers", self.connected_peers)
            };
            format!("ON AIR ({peers})")
        } else {
            "Standby".to_string()
        };
        let mute_suffix = if self.muted { " • Muted" } else { "" };
        format!(
            "AudioShare Ultra — {state} • {}{mute_suffix}",
            self.active_preset.label()
        )
    }

    /// Disabled status header item at the top of the tray context menu.
    pub(crate) fn status_menu_label(&self) -> String {
        if self.host_running {
            let peers = if self.connected_peers == 1 {
                "1 peer".to_string()
            } else {
                format!("{} peers", self.connected_peers)
            };
            format!("Status: ON AIR ({peers})")
        } else {
            "Status: Standby".to_string()
        }
    }

    /// Dynamic label for the broadcast mute toggle menu item.
    pub(crate) fn mute_menu_label(&self) -> &'static str {
        if self.muted {
            "Unmute Broadcast"
        } else {
            "Mute Broadcast"
        }
    }

    /// Dynamic label for the Virtual Speaker toggle menu item.
    pub(crate) fn virtual_speaker_menu_label(&self) -> &'static str {
        if self.virtual_speaker_active && self.virtual_speaker_paused {
            "Virtual Speaker: PAUSED"
        } else if self.virtual_speaker_active {
            "Virtual Speaker: ON (Mute PC)"
        } else {
            "Virtual Speaker: OFF"
        }
    }

    /// Checked state for the Virtual Speaker toggle menu item (unchecked while paused).
    pub(crate) fn virtual_speaker_checked(&self) -> bool {
        self.virtual_speaker_active && !self.virtual_speaker_paused
    }

    /// Formatted label for a stream preset menu item.
    pub(crate) fn preset_menu_label(preset: StreamPreset, active: StreamPreset) -> String {
        if preset == active {
            format!("● Preset: {}", preset.label())
        } else {
            format!("Preset: {}", preset.label())
        }
    }
}

/// Error message returned when Linux `linux-tray` is compiled without a GTK main loop.
#[cfg_attr(not(any(all(target_os = "linux", feature = "linux-tray"), test)), allow(dead_code))]
pub(crate) const LINUX_TRAY_GTK_UNSUPPORTED_ERR: &str =
    "Linux tray-icon requires an initialized GTK main loop; falling back to headless windowed mode";

/// Detected Linux desktop tray capability (without ever initializing GTK3).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinuxTrayCapability {
    /// Headless/CI environment with no display server or D-Bus session bus.
    HeadlessNoSession,
    /// Display server present, but no D-Bus session bus for StatusNotifierItem.
    DisplayNoDbusBus,
    /// D-Bus session bus detected, but `eframe` 0.37 does not run a GTK3 main loop.
    SessionBusNoGtkMainLoop,
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
impl LinuxTrayCapability {
    /// Whether a native GTK-backed `tray-icon` can safely initialize on the
    /// current thread. Always `false` under `eframe` 0.37 to stay panic-free.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn supports_gtk_tray(self) -> bool {
        false
    }

    /// Short human-readable diagnostic describing the fallback reason.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn reason(self) -> &'static str {
        match self {
            Self::HeadlessNoSession => "headless environment (no display/D-Bus session)",
            Self::DisplayNoDbusBus => "D-Bus session bus unavailable for StatusNotifierItem",
            Self::SessionBusNoGtkMainLoop => LINUX_TRAY_GTK_UNSUPPORTED_ERR,
        }
    }
}

/// Pure environment-based Linux tray capability probe for deterministic tests.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn detect_linux_tray_capability_from_env(
    dbus_session_bus: Option<&str>,
    display: Option<&str>,
    wayland_display: Option<&str>,
) -> LinuxTrayCapability {
    let has_non_empty = |v: Option<&str>| v.map(|s| !s.trim().is_empty()).unwrap_or(false);
    let has_dbus = has_non_empty(dbus_session_bus);
    let has_display = has_non_empty(display) || has_non_empty(wayland_display);

    if has_dbus {
        LinuxTrayCapability::SessionBusNoGtkMainLoop
    } else if has_display {
        LinuxTrayCapability::DisplayNoDbusBus
    } else {
        LinuxTrayCapability::HeadlessNoSession
    }
}

/// Inspect the current process environment for Linux D-Bus / display session
/// availability without touching GTK3 or spawning threads.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn detect_linux_tray_capability() -> LinuxTrayCapability {
    let dbus = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    let display = std::env::var("DISPLAY").ok();
    let wayland = std::env::var("WAYLAND_DISPLAY").ok();
    detect_linux_tray_capability_from_env(dbus.as_deref(), display.as_deref(), wayland.as_deref())
}

#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-tray"))]
#[cfg_attr(all(target_os = "linux", feature = "linux-tray"), allow(dead_code))]
struct NativeTrayHandle {
    tray_icon: tray_icon::TrayIcon,
    status_item: tray_icon::menu::MenuItem,
    mute_item: tray_icon::menu::MenuItem,
    virtual_speaker_item: tray_icon::menu::CheckMenuItem,
    preset_balanced_item: tray_icon::menu::CheckMenuItem,
    preset_gaming_item: tray_icon::menu::CheckMenuItem,
    preset_audiophile_item: tray_icon::menu::CheckMenuItem,
}

#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-tray"))]
impl NativeTrayHandle {
    #[cfg(all(target_os = "linux", feature = "linux-tray"))]
    fn try_create(
        _ctx: &egui::Context,
        _icon_rgba: Vec<u8>,
        _icon_width: u32,
        _icon_height: u32,
        _action_tx: mpsc::Sender<TrayAction>,
    ) -> Result<Self, &'static str> {
        // eframe on Linux uses winit without GTK3 initialization or a GTK main loop;
        // calling tray-icon/muda's gtk::Menu::new() would panic inside assert_initialized_main_thread!().
        Err(LINUX_TRAY_GTK_UNSUPPORTED_ERR)
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn try_create(
        ctx: &egui::Context,
        icon_rgba: Vec<u8>,
        icon_width: u32,
        icon_height: u32,
        action_tx: mpsc::Sender<TrayAction>,
    ) -> Result<Self, &'static str> {
        use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
        use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

        let initial = TraySnapshot::default();
        let status_item = MenuItem::new(initial.status_menu_label(), false, None);
        let show_item = MenuItem::with_id(MENU_ID_SHOW, "Show AudioShare Ultra", true, None);
        let hide_item = MenuItem::with_id(MENU_ID_HIDE, "Hide to Tray", true, None);
        let mute_item =
            MenuItem::with_id(MENU_ID_TOGGLE_MUTE, initial.mute_menu_label(), true, None);
        let virtual_speaker_item = CheckMenuItem::with_id(
            MENU_ID_TOGGLE_VIRTUAL_SPEAKER,
            initial.virtual_speaker_menu_label(),
            true,
            initial.virtual_speaker_checked(),
            None,
        );
        let preset_balanced_item = CheckMenuItem::with_id(
            MENU_ID_PRESET_BALANCED,
            TraySnapshot::preset_menu_label(StreamPreset::Balanced, initial.active_preset),
            true,
            initial.active_preset == StreamPreset::Balanced,
            None,
        );
        let preset_gaming_item = CheckMenuItem::with_id(
            MENU_ID_PRESET_GAMING,
            TraySnapshot::preset_menu_label(StreamPreset::Gaming, initial.active_preset),
            true,
            initial.active_preset == StreamPreset::Gaming,
            None,
        );
        let preset_audiophile_item = CheckMenuItem::with_id(
            MENU_ID_PRESET_AUDIOPHILE,
            TraySnapshot::preset_menu_label(StreamPreset::Audiophile, initial.active_preset),
            true,
            initial.active_preset == StreamPreset::Audiophile,
            None,
        );
        let quit_item = MenuItem::with_id(MENU_ID_QUIT, "Quit AudioShare Ultra", true, None);

        let menu = Menu::new();
        let _ = menu.append_items(&[
            &status_item,
            &PredefinedMenuItem::separator(),
            &show_item,
            &hide_item,
            &PredefinedMenuItem::separator(),
            &mute_item,
            &virtual_speaker_item,
            &PredefinedMenuItem::separator(),
            &preset_balanced_item,
            &preset_gaming_item,
            &preset_audiophile_item,
            &PredefinedMenuItem::separator(),
            &quit_item,
        ]);

        let icon = Icon::from_rgba(icon_rgba, icon_width, icon_height)
            .map_err(|_| "invalid tray icon RGBA buffer")?;
        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(initial.tooltip())
            .with_icon(icon)
            .with_menu_on_left_click(false)
            .build()
            .map_err(|_| "failed to initialize native tray icon")?;

        // Wake the egui event loop immediately when a tray menu item or tray icon is clicked.
        // Wrap mpsc::Sender in Arc<Mutex<_>> because muda/tray-icon require Fn + Send + Sync + 'static
        // and std::sync::mpsc::Sender is !Sync.
        let shared_tx = std::sync::Arc::new(std::sync::Mutex::new(action_tx));
        let menu_tx = std::sync::Arc::clone(&shared_tx);
        let menu_ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if let Some(action) = TrayAction::from_menu_id(event.id.0.as_str()) {
                if let Ok(tx) = menu_tx.lock() {
                    let _ = tx.send(action);
                }
                menu_ctx.request_repaint();
            }
        }));

        let icon_tx = shared_tx;
        let icon_ctx = ctx.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            let show = matches!(
                event,
                TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } | TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            );
            if show {
                if let Ok(tx) = icon_tx.lock() {
                    let _ = tx.send(TrayAction::ShowWindow);
                }
                icon_ctx.request_repaint();
            }
        }));

        Ok(Self {
            tray_icon,
            status_item,
            mute_item,
            virtual_speaker_item,
            preset_balanced_item,
            preset_gaming_item,
            preset_audiophile_item,
        })
    }

    fn apply_snapshot(&self, snapshot: TraySnapshot) {
        let _ = self.tray_icon.set_tooltip(Some(snapshot.tooltip()));
        self.status_item.set_text(snapshot.status_menu_label());
        self.mute_item.set_text(snapshot.mute_menu_label());
        self.virtual_speaker_item
            .set_text(snapshot.virtual_speaker_menu_label());
        self.virtual_speaker_item
            .set_checked(snapshot.virtual_speaker_checked());

        self.preset_balanced_item
            .set_text(TraySnapshot::preset_menu_label(
                StreamPreset::Balanced,
                snapshot.active_preset,
            ));
        self.preset_balanced_item
            .set_checked(snapshot.active_preset == StreamPreset::Balanced);

        self.preset_gaming_item
            .set_text(TraySnapshot::preset_menu_label(
                StreamPreset::Gaming,
                snapshot.active_preset,
            ));
        self.preset_gaming_item
            .set_checked(snapshot.active_preset == StreamPreset::Gaming);

        self.preset_audiophile_item
            .set_text(TraySnapshot::preset_menu_label(
                StreamPreset::Audiophile,
                snapshot.active_preset,
            ));
        self.preset_audiophile_item
            .set_checked(snapshot.active_preset == StreamPreset::Audiophile);
    }
}

/// Cross-platform system tray controller with snapshot deduplication and
/// non-blocking action polling.
pub(crate) struct TrayController {
    action_rx: mpsc::Receiver<TrayAction>,
    #[cfg_attr(not(test), allow(dead_code))]
    action_tx: mpsc::Sender<TrayAction>,
    last_snapshot: Option<TraySnapshot>,
    #[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-tray"))]
    native: Option<NativeTrayHandle>,
}

impl TrayController {
    /// Returns `true` when this target can consume a native tray icon RGBA
    /// buffer at startup (Linux tray is unsupported under `eframe` 0.37).
    pub(crate) const fn needs_native_icon() -> bool {
        cfg!(any(target_os = "windows", target_os = "macos"))
    }

    /// Side-effect-free controller for unit tests and headless environments.
    pub(crate) fn noop() -> Self {
        let (action_tx, action_rx) = mpsc::channel();
        Self {
            action_rx,
            action_tx,
            last_snapshot: None,
            #[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-tray"))]
            native: None,
        }
    }

    /// Initialize the native tray icon when supported by the current target and
    /// desktop session, falling back gracefully to a no-op controller otherwise.
    pub(crate) fn new(
        ctx: &egui::Context,
        icon_rgba: Vec<u8>,
        icon_width: u32,
        icon_height: u32,
    ) -> Self {
        let (action_tx, action_rx) = mpsc::channel();
        #[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-tray"))]
        let native = NativeTrayHandle::try_create(
            ctx,
            icon_rgba,
            icon_width,
            icon_height,
            action_tx.clone(),
        )
        .ok();
        #[cfg(not(any(target_os = "windows", target_os = "macos", feature = "linux-tray")))]
        {
            #[cfg(target_os = "linux")]
            let _cap = detect_linux_tray_capability();
            let _ = (ctx, icon_rgba, icon_width, icon_height);
        }

        Self {
            action_rx,
            action_tx,
            last_snapshot: None,
            #[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-tray"))]
            native,
        }
    }

    /// Returns `true` if a live native OS tray icon is active.
    pub(crate) fn is_native_active(&self) -> bool {
        #[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-tray"))]
        {
            self.native.is_some()
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", feature = "linux-tray")))]
        {
            false
        }
    }

    /// Drain all pending tray actions queued since the previous frame.
    pub(crate) fn poll_actions(&mut self) -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(action) = self.action_rx.try_recv() {
            actions.push(action);
        }
        actions
    }

    /// Push a new state snapshot to the tray if and only if it differs from the
    /// last applied snapshot. Returns `true` when an update was applied.
    pub(crate) fn sync_snapshot(&mut self, snapshot: TraySnapshot) -> bool {
        if self.last_snapshot.as_ref() == Some(&snapshot) {
            return false;
        }
        self.last_snapshot = Some(snapshot);
        #[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-tray"))]
        if let Some(ref native) = self.native {
            native.apply_snapshot(snapshot);
        }
        true
    }

    /// Release the native tray icon handle and clear process-global event
    /// handlers during application shutdown.
    pub(crate) fn shutdown(&mut self) {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            tray_icon::menu::MenuEvent::set_event_handler(None::<fn(tray_icon::menu::MenuEvent)>);
            tray_icon::TrayIconEvent::set_event_handler(None::<fn(tray_icon::TrayIconEvent)>);
        }
        #[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-tray"))]
        {
            self.native = None;
        }
        self.last_snapshot = None;
    }

    #[cfg(test)]
    pub(crate) fn inject_action_for_test(&self, action: TrayAction) {
        let _ = self.action_tx.send(action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tray_action_menu_id_roundtrip() {
        let all = [
            TrayAction::ShowWindow,
            TrayAction::HideWindow,
            TrayAction::ToggleMute,
            TrayAction::ToggleVirtualSpeaker,
            TrayAction::SetPreset(StreamPreset::Balanced),
            TrayAction::SetPreset(StreamPreset::Gaming),
            TrayAction::SetPreset(StreamPreset::Audiophile),
            TrayAction::Quit,
        ];
        for action in all {
            let id = action.menu_id();
            assert_eq!(TrayAction::from_menu_id(id), Some(action));
        }
        assert_eq!(TrayAction::from_menu_id(""), None);
        assert_eq!(TrayAction::from_menu_id("audioshare.unknown"), None);
    }

    #[test]
    fn test_tray_snapshot_menu_label_formatting() {
        let standby = TraySnapshot::default();
        assert_eq!(standby.status_menu_label(), "Status: Standby");
        assert_eq!(standby.mute_menu_label(), "Mute Broadcast");
        assert_eq!(
            standby.virtual_speaker_menu_label(),
            "Virtual Speaker: OFF"
        );
        assert_eq!(
            standby.tooltip(),
            "AudioShare Ultra — Standby • Balanced"
        );
        assert_eq!(
            TraySnapshot::preset_menu_label(StreamPreset::Balanced, StreamPreset::Balanced),
            "● Preset: Balanced"
        );
        assert_eq!(
            TraySnapshot::preset_menu_label(StreamPreset::Gaming, StreamPreset::Balanced),
            "Preset: Gaming"
        );

        let live_one = TraySnapshot {
            host_running: true,
            muted: true,
            virtual_speaker_active: true,
            virtual_speaker_paused: false,
            active_preset: StreamPreset::Gaming,
            connected_peers: 1,
        };
        assert_eq!(live_one.status_menu_label(), "Status: ON AIR (1 peer)");
        assert_eq!(live_one.mute_menu_label(), "Unmute Broadcast");
        assert_eq!(
            live_one.virtual_speaker_menu_label(),
            "Virtual Speaker: ON (Mute PC)"
        );
        assert!(live_one.virtual_speaker_checked());

        let paused = TraySnapshot {
            virtual_speaker_paused: true,
            ..live_one
        };
        assert_eq!(paused.virtual_speaker_menu_label(), "Virtual Speaker: PAUSED");
        assert!(
            !paused.virtual_speaker_checked(),
            "paused virtual speaker must not appear checked in native tray menu"
        );
        assert_eq!(
            live_one.tooltip(),
            "AudioShare Ultra — ON AIR (1 peer) • Gaming • Muted"
        );

        let live_multi = TraySnapshot {
            connected_peers: 3,
            muted: false,
            active_preset: StreamPreset::Audiophile,
            ..live_one
        };
        assert_eq!(live_multi.status_menu_label(), "Status: ON AIR (3 peers)");
        assert_eq!(
            live_multi.tooltip(),
            "AudioShare Ultra — ON AIR (3 peers) • Audiophile"
        );
    }

    #[test]
    fn test_tray_controller_snapshot_dedup_and_action_polling() {
        let mut ctrl = TrayController::noop();
        assert!(!ctrl.is_native_active());

        let snap_a = TraySnapshot::default();
        assert!(ctrl.sync_snapshot(snap_a), "first sync must apply");
        assert!(!ctrl.sync_snapshot(snap_a), "identical snapshot must dedup");

        let snap_b = TraySnapshot {
            host_running: true,
            connected_peers: 2,
            ..snap_a
        };
        assert!(ctrl.sync_snapshot(snap_b), "changed snapshot must apply");
        assert!(!ctrl.sync_snapshot(snap_b), "repeat snapshot must dedup");

        ctrl.inject_action_for_test(TrayAction::ToggleMute);
        ctrl.inject_action_for_test(TrayAction::SetPreset(StreamPreset::Gaming));
        ctrl.inject_action_for_test(TrayAction::Quit);
        assert_eq!(
            ctrl.poll_actions(),
            vec![
                TrayAction::ToggleMute,
                TrayAction::SetPreset(StreamPreset::Gaming),
                TrayAction::Quit,
            ]
        );
        assert!(ctrl.poll_actions().is_empty());

        ctrl.shutdown();
        assert!(
            ctrl.sync_snapshot(snap_b),
            "shutdown must clear cached snapshot"
        );
    }

    #[test]
    fn test_tray_event_handler_sender_wrapper_is_send_sync_static() {
        fn assert_handler_bounds<F: Fn(TrayAction) + Send + Sync + 'static>(_: F) {}
        let (tx, rx) = mpsc::channel::<TrayAction>();
        let shared_tx = std::sync::Arc::new(std::sync::Mutex::new(tx));
        let handler_tx = std::sync::Arc::clone(&shared_tx);
        let handler = move |action: TrayAction| {
            if let Ok(guard) = handler_tx.lock() {
                let _ = guard.send(action);
            }
        };
        handler(TrayAction::ShowWindow);
        assert_handler_bounds(handler);
        assert_eq!(rx.try_recv().ok(), Some(TrayAction::ShowWindow));
    }

    #[test]
    fn test_tray_controller_new_falls_back_gracefully_without_panicking_on_linux() {
        assert!(LINUX_TRAY_GTK_UNSUPPORTED_ERR.contains("GTK main loop"));
        #[cfg(target_os = "linux")]
        {
            let ctx = egui::Context::default();
            let rgba = vec![255u8; 4 * 4 * 4];
            let ctrl = TrayController::new(&ctx, rgba, 4, 4);
            assert!(
                !ctrl.is_native_active(),
                "Linux without GTK main loop must fall back gracefully instead of panicking"
            );
        }
    }
}
