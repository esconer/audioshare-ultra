//! Platform glue tests for the Windows firewall UAC helper.
//!
//! The Win32 `ShellExecuteExW("runas", ...)` UAC launcher in
//! `discovery_and_os.rs` is Windows-gated, so these tests use two layers on
//! Linux:
//!   1. a pure local mirror of the `.cmd` script sanitizer/builder, exercised
//!      with paths containing spaces, Unicode, quotes, `%`, `&`, and newlines;
//!   2. a compile-time source guard (`include_str!`) that fails if production
//!      drifts back to nested PowerShell `-Command` or hidden `-EncodedCommand`
//!      UAC launchers that Defender/AV kills on Windows 10/11.

fn sanitize_cmd_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' | '\r' | '\n' | '\0' => {}
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out
}

/// Mirror of the production native `netsh.exe` `.cmd` firewall builder.
fn build_firewall_cmd(exe_path: &str) -> String {
    let mut script = String::from(
        "@echo off\r\n\
         chcp 65001 >nul 2>&1\r\n\
         \"%SystemRoot%\\System32\\netsh.exe\" advfirewall firewall delete rule name=\"AudioShare_Ultra_UDP\" >nul 2>&1\r\n\
         \"%SystemRoot%\\System32\\netsh.exe\" advfirewall firewall delete rule name=\"AudioShare_Ultra_App\" >nul 2>&1\r\n",
    );
    if !exe_path.is_empty() {
        let safe_exe = sanitize_cmd_double_quoted(exe_path);
        script.push_str(&format!(
            "\"%SystemRoot%\\System32\\netsh.exe\" advfirewall firewall delete rule name=all dir=in program=\"{safe_exe}\" >nul 2>&1\r\n\
             \"%SystemRoot%\\System32\\netsh.exe\" advfirewall firewall add rule name=\"AudioShare_Ultra_App\" dir=in action=allow program=\"{safe_exe}\" profile=any >nul 2>&1\r\n"
        ));
    }
    script.push_str(
        "\"%SystemRoot%\\System32\\netsh.exe\" advfirewall firewall add rule name=\"AudioShare_Ultra_UDP\" dir=in action=allow protocol=UDP localport=65530-65532 profile=any >nul 2>&1\r\n\
         exit /b %ERRORLEVEL%\r\n",
    );
    script
}

#[test]
fn uac_cmd_script_survives_spaced_unicode_percent_and_quoted_paths() {
    for exe in [
        r"C:\Program Files\AudioShare Ultra\as-ultra.exe",
        r"C:\Users\First Last\Downloads\Über Audio\as-ultra.exe",
        r"C:\Tools\O'Brien & Co\100% Audio\as-ultra.exe",
        "C:\\Tools\\say\"hi\"\r\necho pwned\\as-ultra.exe",
        "",
    ] {
        let script = build_firewall_cmd(exe);
        assert!(script.contains("chcp 65001"));
        assert!(script.contains("profile=any"));
        assert!(script.contains("AudioShare_Ultra_UDP"));
        assert!(script.contains("exit /b %ERRORLEVEL%"));
        if !exe.is_empty() {
            let expected = sanitize_cmd_double_quoted(exe);
            assert!(
                script.contains(&format!("program=\"{expected}\"")),
                "sanitized exe path lost from generated cmd: {exe}"
            );
            assert!(
                script.contains(&format!("delete rule name=all dir=in program=\"{expected}\"")),
                "native netsh per-exe block-rule purge missing for: {exe}"
            );
        }
        // Verify injected newline cannot create an extra command line.
        assert!(
            !script.lines().any(|l| l.trim_start().starts_with("echo pwned")),
            "newline injection escaped into a separate batch line"
        );
    }
}

/// Compile-time drift guard over the actual production source: ensures the
/// Windows UAC firewall helper uses direct `ShellExecuteExW` + native
/// `netsh.exe` and never regresses to nested PowerShell `-Command` or hidden
/// `-EncodedCommand` UAC elevation.
#[test]
fn production_source_uses_direct_shellexecute_netsh_uac_and_probe_fallback() {
    const SOURCE: &str = include_str!("../../host-engine/src/discovery_and_os.rs");
    assert!(
        SOURCE.contains("fn ShellExecuteExW"),
        "production firewall UAC launcher must use Win32 ShellExecuteExW"
    );
    assert!(
        SOURCE.contains("delete rule name=all dir=in program="),
        "production firewall opener must purge per-exe Block rules via native netsh"
    );
    assert!(
        SOURCE.contains("parse_windows_firewall_probe_stdout"),
        "production firewall probe must fall through to netsh on PS_ERR"
    );
    assert!(
        !SOURCE.contains("Start-Process -FilePath 'powershell' -Verb RunAs"),
        "nested PowerShell Start-Process -Verb RunAs UAC launcher regressed"
    );
    assert!(
        !SOURCE.contains("'-NoProfile','-NonInteractive','-Command'"),
        "nested -Command launcher regressed in production source"
    );
    assert!(
        !SOURCE.contains("ps_inner.replace"),
        "backslash-escaped nested quoting regressed in production source"
    );
}
