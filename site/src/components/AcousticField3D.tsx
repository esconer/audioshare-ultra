import { createEffect, onCleanup } from "solid-js";
import * as THREE from "three";
import { dspEngine } from "../audio/dspEngine";
import { PRESETS, type DirectionId, type PresetId } from "../data/content";

export interface AcousticField3DProps {
  preset: () => PresetId;
  direction: () => DirectionId;
  usbPlugged: () => boolean;
  theme: () => "dark" | "light";
  bass: () => number; // -12..12
  mid: () => number;  // -12..12
  air: () => number;  // -12..12
  yankTick: () => number;
}

export function AcousticField3D(props: AcousticField3DProps) {
  let hostRef!: HTMLDivElement;

  createEffect(
    () => undefined,
    () => {
      const container = hostRef;
      if (!container) return;

      const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      let renderer: THREE.WebGLRenderer | null = null;
      try {
        renderer = new THREE.WebGLRenderer({
          antialias: true,
          alpha: true,
          powerPreference: "high-performance",
        });
      } catch {
        return;
      }

      renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
      renderer.setSize(
        container.clientWidth || window.innerWidth,
        container.clientHeight || window.innerHeight
      );
      container.innerHTML = "";
      container.appendChild(renderer.domElement);

      const scene = new THREE.Scene();
      const camera = new THREE.PerspectiveCamera(
        44,
        (container.clientWidth || window.innerWidth) /
          Math.max(1, container.clientHeight || window.innerHeight),
        0.1,
        100
      );
      camera.position.set(0, 3.6, 9.2);
      camera.lookAt(0, -0.85, -0.5);

      const root = new THREE.Group();
      scene.add(root);

      // === 1. 28-ROW 3D TOPOGRAPHIC FFT ACOUSTIC TERRAIN WITH VERTEX-COLOR PEAK GLOW ===
      const ROWS = 28;
      const COLS = 88;
      const WIDTH = 14.4;
      const DEPTH = 8.6;

      const ridgeLines: Array<{
        line: THREE.Line;
        geo: THREE.BufferGeometry;
        mat: THREE.LineBasicMaterial;
        positions: Float32Array;
        colors: Float32Array;
        rowNorm: number;
        z: number;
      }> = [];

      for (let r = 0; r < ROWS; r++) {
        const rowNorm = r / (ROWS - 1);
        const z = -DEPTH * 0.62 + rowNorm * DEPTH;
        const positions = new Float32Array(COLS * 3);
        const colors = new Float32Array(COLS * 3);
        const geo = new THREE.BufferGeometry();
        geo.setAttribute("position", new THREE.BufferAttribute(positions, 3));
        geo.setAttribute("color", new THREE.BufferAttribute(colors, 3));
        const mat = new THREE.LineBasicMaterial({
          vertexColors: true,
          transparent: true,
          opacity: 0.16 + rowNorm * 0.68,
        });
        const line = new THREE.Line(geo, mat);
        root.add(line);
        ridgeLines.push({ line, geo, mat, positions, colors, rowNorm, z });
      }

      // === 2. LEFT TRANSDUCER: PC HOST CORE (FRAMED CLEANLY BELOW HEADLINE) ===
      const NODE_Y = -0.35;
      const NODE_Z = 0.65;
      const NODE_X = 4.15;

      const pcGroup = new THREE.Group();
      pcGroup.position.set(-NODE_X, NODE_Y, NODE_Z);
      root.add(pcGroup);

      const pcCoreMat = new THREE.MeshBasicMaterial({
        color: 0x38bdf8,
        wireframe: true,
        transparent: true,
        opacity: 0.62,
      });
      const pcCore = new THREE.Mesh(new THREE.IcosahedronGeometry(0.84, 1), pcCoreMat);
      pcGroup.add(pcCore);

      const pcInnerMat = new THREE.MeshBasicMaterial({
        color: 0xff4d00,
        wireframe: true,
        transparent: true,
        opacity: 0.42,
      });
      const pcInner = new THREE.Mesh(new THREE.OctahedronGeometry(0.36, 0), pcInnerMat);
      pcGroup.add(pcInner);

      // === 3. RIGHT TRANSDUCER: ANDROID DOUBLE-GIMBAL HERO HALO (CLEAR OF SPEC CARD) ===
      const rxGroup = new THREE.Group();
      rxGroup.position.set(NODE_X, NODE_Y, NODE_Z);
      root.add(rxGroup);

      const haloMat1 = new THREE.MeshBasicMaterial({
        color: 0x00e599,
        wireframe: true,
        transparent: true,
        opacity: 0.68,
      });
      const haloRing1 = new THREE.Mesh(new THREE.TorusGeometry(0.82, 0.038, 10, 48), haloMat1);
      rxGroup.add(haloRing1);

      const haloMat2 = new THREE.MeshBasicMaterial({
        color: 0xff4d00,
        transparent: true,
        opacity: 0.68,
      });
      const haloRing2 = new THREE.Mesh(new THREE.TorusGeometry(0.52, 0.018, 8, 48), haloMat2);
      rxGroup.add(haloRing2);

      // === 4. PRIMARY WIRED USB TETHER BEAM (SNAPS APART ON CORD-PULL FAILOVER!) ===
      const USB_PTS = 48;
      const usbPos = new Float32Array(USB_PTS * 3);
      const usbGeo = new THREE.BufferGeometry();
      usbGeo.setAttribute("position", new THREE.BufferAttribute(usbPos, 3));
      const usbMat = new THREE.LineBasicMaterial({
        color: 0x38bdf8,
        transparent: true,
        opacity: 0.94,
      });
      const usbLine = new THREE.Line(usbGeo, usbMat);
      root.add(usbLine);

      // === 5. WARM-STANDBY WI-FI PARABOLIC RF ARC (FLARES TO 100% ON USB YANK!) ===
      const WIFI_PTS = 48;
      const wifiPos = new Float32Array(WIFI_PTS * 3);
      const wifiGeo = new THREE.BufferGeometry();
      wifiGeo.setAttribute("position", new THREE.BufferAttribute(wifiPos, 3));
      const wifiMat = new THREE.LineBasicMaterial({
        color: 0x00e599,
        transparent: true,
        opacity: 0.22,
      });
      const wifiArc = new THREE.Line(wifiGeo, wifiMat);
      root.add(wifiArc);

      // === 6. STREAMING PACKET SPARKS ===
      const SPARKS = 180;
      const sparkPos = new Float32Array(SPARKS * 3);
      const sparkT = new Float32Array(SPARKS);
      const sparkSpread = new Float32Array(SPARKS);
      for (let i = 0; i < SPARKS; i++) {
        sparkT[i] = Math.random();
        sparkSpread[i] = (Math.random() - 0.5) * 2;
      }
      const sparkGeo = new THREE.BufferGeometry();
      sparkGeo.setAttribute("position", new THREE.BufferAttribute(sparkPos, 3));
      const sparkMat = new THREE.PointsMaterial({
        color: 0xff4d00,
        size: 0.092,
        transparent: true,
        opacity: 0.9,
      });
      const sparks = new THREE.Points(sparkGeo, sparkMat);
      root.add(sparks);

      let ptrX = 0;
      let ptrY = 0;
      let curX = 0;
      let curY = 0;
      let scrollRatio = 0;
      let yankEnergy = 0;
      let lastYankTick = props.yankTick();

      const onPointerMove = (e: PointerEvent) => {
        ptrX = (e.clientX / Math.max(1, window.innerWidth) - 0.5) * 2;
        ptrY = (e.clientY / Math.max(1, window.innerHeight) - 0.5) * 2;
      };
      const onScroll = () => {
        const max = Math.max(1, document.documentElement.scrollHeight - window.innerHeight);
        scrollRatio = Math.min(1, Math.max(0, window.scrollY / max));
      };
      const onResize = () => {
        if (!renderer) return;
        const w = container.clientWidth || window.innerWidth;
        const h = Math.max(1, container.clientHeight || window.innerHeight);
        camera.aspect = w / h;
        camera.updateProjectionMatrix();
        renderer.setSize(w, h);
      };

      window.addEventListener("pointermove", onPointerMove, { passive: true });
      window.addEventListener("scroll", onScroll, { passive: true });
      window.addEventListener("resize", onResize);
      onScroll();

      const clock = new THREE.Clock();
      let raf = 0;
      let contextLost = false;

      const onContextLost = (ev: Event) => {
        ev.preventDefault();
        contextLost = true;
        cancelAnimationFrame(raf);
        raf = 0;
      };
      const onContextRestored = () => {
        contextLost = false;
        clock.getDelta();
        if (!raf) {
          raf = requestAnimationFrame(frame);
        }
      };
      renderer.domElement.addEventListener("webglcontextlost", onContextLost);
      renderer.domElement.addEventListener("webglcontextrestored", onContextRestored);

      const cBase = new THREE.Color();
      const cPeak = new THREE.Color();
      const cSignal = new THREE.Color();
      const cWifi = new THREE.Color();
      const cTmp = new THREE.Color();

      function frame() {
        if (!renderer || contextLost) return;
        const dt = Math.min(clock.getDelta(), 0.05);
        const t = clock.elapsedTime;

        const isLight = props.theme() === "light";
        const plugged = props.usbPlugged();
        const presetSpec = PRESETS[props.preset()];
        const dir = props.direction();
        const flow = dir === "phone-to-pc" ? -1 : 1;
        const liveAudio = dspEngine.getLiveLevels();

        const yTick = props.yankTick();
        if (yTick !== lastYankTick) {
          lastYankTick = yTick;
          yankEnergy = 1.0;
        }
        yankEnergy = Math.max(0, yankEnergy - dt * 1.55);

        if (isLight) {
          cBase.set(plugged ? "#1e293b" : "#0f4c3a");
          cPeak.set(plugged ? "#02679e" : "#007d53");
          cSignal.set("#d93d00");
          cWifi.set("#007d53");
        } else {
          cBase.set(plugged ? "#1d6fa3" : "#0e8a64");
          cPeak.set(plugged ? "#38bdf8" : presetSpec.primaryHex);
          cSignal.set("#ff4d00");
          cWifi.set("#00e599");
        }

        pcCoreMat.color.copy(cPeak);
        pcInnerMat.color.copy(cSignal);
        haloMat1.color.copy(plugged ? cPeak : cWifi);
        haloMat2.color.copy(cSignal);
        usbMat.color.copy(yankEnergy > 0.15 ? cSignal : cPeak);
        wifiMat.color.copy(yankEnergy > 0.15 ? cSignal : cWifi);
        sparkMat.color.copy(yankEnergy > 0.1 ? cSignal : plugged ? cPeak : cWifi);

        const bassBoost = 1 + props.bass() / 10.5;
        const midBoost = 1 + props.mid() / 10.5;
        const airBoost = 1 + props.air() / 10.5;
        const speed = reducedMotion ? 0.12 : presetSpec.waveSpeed * (plugged ? 1.15 : 0.94);
        const freq = presetSpec.waveFreq;

        for (let r = 0; r < ROWS; r++) {
          const row = ridgeLines[r];
          row.mat.opacity = isLight
            ? 0.11 + row.rowNorm * 0.52
            : 0.12 + row.rowNorm * 0.68;

          const pos = row.positions;
          const col = row.colors;
          for (let c = 0; c < COLS; c++) {
            const u = c / (COLS - 1);
            const x = (u - 0.5) * WIDTH;

            const lowW = Math.exp(-Math.pow((u - 0.22) * 4.2, 2)) * bassBoost;
            const midW = Math.exp(-Math.pow((u - 0.5) * 4.4, 2)) * midBoost;
            const airW = Math.exp(-Math.pow((u - 0.78) * 4.6, 2)) * airBoost;
            const eqEnv = 0.22 + (lowW + midW + airW) * 0.88;

            const edgeTaper = Math.sin(u * Math.PI);
            const w1 = Math.sin(u * Math.PI * freq * 2.1 - t * speed * 2.3 * flow + row.rowNorm * 3.8);
            const w2 = Math.cos(u * Math.PI * freq * 4.2 + t * speed * 1.4 - row.rowNorm * 5.2) * 0.42;
            const glitch = yankEnergy * Math.sin(u * 40 + t * 30 + r) * 0.72;

            // Real Web Audio FFT energy boost when live auditioning is active
            let fftLift = 0;
            if (liveAudio) {
              const bin = Math.min(liveAudio.fft.length - 1, Math.floor(u * 44));
              fftLift = (liveAudio.fft[bin] / 255) * 1.15 * row.rowNorm;
            }

            const amp =
              (Math.abs(w1 + w2) * 0.88 * presetSpec.waveAmp * eqEnv + fftLift + glitch) *
              edgeTaper;
            const y = -1.65 + amp;

            pos[c * 3] = x;
            pos[c * 3 + 1] = y;
            pos[c * 3 + 2] = row.z;

            const peakNorm = Math.min(1, Math.max(0, amp / 1.55));
            cTmp.copy(cBase).lerp(cPeak, Math.min(1, peakNorm * 1.35));
            if (peakNorm > 0.68 || (yankEnergy > 0.22 && r % 3 === 0)) {
              const hotMix = Math.max((peakNorm - 0.68) * 2.4, yankEnergy * 0.9);
              cTmp.lerp(cSignal, Math.min(1, hotMix));
            }
            col[c * 3] = cTmp.r;
            col[c * 3 + 1] = cTmp.g;
            col[c * 3 + 2] = cTmp.b;
          }
          row.geo.attributes.position.needsUpdate = true;
          row.geo.attributes.color.needsUpdate = true;
        }

        // Primary Wired USB Tether Beam between PC Core and Android Halo
        const span = NODE_X - 0.45;
        usbMat.opacity = plugged ? 0.94 : Math.max(0.06, yankEnergy * 0.95);
        for (let i = 0; i < USB_PTS; i++) {
          const u = i / (USB_PTS - 1);
          const x = -span + u * (span * 2);
          const midSplit = Math.abs(u - 0.5) < 0.13 && !plugged ? -1.15 : 0;
          const y = plugged
            ? NODE_Y + Math.sin(u * Math.PI * 6 - t * 9.5 * flow) * 0.032
            : NODE_Y - Math.sin(u * Math.PI) * (0.85 + yankEnergy * 1.05) + midSplit;
          usbPos[i * 3] = x;
          usbPos[i * 3 + 1] = y;
          usbPos[i * 3 + 2] = NODE_Z;
        }
        usbGeo.attributes.position.needsUpdate = true;

        // Warm-Standby Wi-Fi Parabolic RF Arc
        wifiMat.opacity = plugged ? (dir === "dual-tier" ? 0.58 : 0.22) : 0.94;
        for (let i = 0; i < WIFI_PTS; i++) {
          const u = i / (WIFI_PTS - 1);
          const x = -span + u * (span * 2);
          const arch = Math.sin(u * Math.PI) * (plugged ? 0.62 : 0.95);
          const rfRipple = Math.sin(u * Math.PI * 10 - t * 7.5 * flow) * (plugged ? 0.04 : 0.11);
          wifiPos[i * 3] = x;
          wifiPos[i * 3 + 1] = NODE_Y + arch + rfRipple;
          wifiPos[i * 3 + 2] = NODE_Z + Math.sin(u * Math.PI) * 0.35;
        }
        wifiGeo.attributes.position.needsUpdate = true;

        // Streaming Packet Sparks
        for (let i = 0; i < SPARKS; i++) {
          sparkT[i] = (sparkT[i] + dt * (plugged ? 0.46 : 0.28) * flow + 1) % 1;
          const u = sparkT[i];
          const x = -span + u * (span * 2);
          const env = Math.sin(u * Math.PI);
          const burst = yankEnergy * sparkSpread[i] * 1.7;
          const useWifiPath = !plugged || (dir === "dual-tier" && i % 2 === 0);
          const y = useWifiPath
            ? NODE_Y + env * 0.95 + Math.sin(u * Math.PI * 5 - t * 4 * flow) * 0.16 + sparkSpread[i] * 0.2 * env + burst
            : NODE_Y + sparkSpread[i] * 0.08 * env + burst;
          const z = NODE_Z + (useWifiPath ? env * 0.35 : 0) + sparkSpread[i] * (useWifiPath ? 0.45 : 0.1) * env;
          sparkPos[i * 3] = x;
          sparkPos[i * 3 + 1] = y;
          sparkPos[i * 3 + 2] = z;
        }
        sparkGeo.attributes.position.needsUpdate = true;

        // Pulse transducer scale subtly with live audio
        const audioScale = liveAudio ? 1 + (liveAudio.leftNorm + liveAudio.rightNorm) * 0.08 : 1;
        pcGroup.scale.setScalar(audioScale);
        rxGroup.scale.setScalar(audioScale);

        if (!reducedMotion) {
          pcCore.rotation.y = t * 0.45 * flow;
          pcCore.rotation.x = t * 0.22;
          pcInner.rotation.y = -t * 0.85 * flow;
          pcInner.rotation.z = t * 0.4;
          haloRing1.rotation.z = t * 0.55 * flow;
          haloRing1.rotation.y = Math.sin(t * 0.6) * 0.45;
          haloRing2.rotation.x = t * 0.72;
          haloRing2.rotation.y = -t * 0.42;
        }

        curX += (ptrX - curX) * 0.05;
        curY += (ptrY - curY) * 0.05;
        const narrow = window.innerWidth < 768;
        camera.position.x = curX * 0.85 + Math.sin(scrollRatio * Math.PI) * 1.4;
        camera.position.y = 3.55 - curY * 0.4 + scrollRatio * 1.25;
        camera.position.z = (narrow ? 13.0 : 9.2) - scrollRatio * 1.05;
        camera.lookAt(0, -0.85, -0.4);

        renderer.render(scene, camera);
        raf = requestAnimationFrame(frame);
      }

      raf = requestAnimationFrame(frame);

      onCleanup(() => {
        cancelAnimationFrame(raf);
        window.removeEventListener("pointermove", onPointerMove);
        window.removeEventListener("scroll", onScroll);
        window.removeEventListener("resize", onResize);
        renderer?.domElement?.removeEventListener("webglcontextlost", onContextLost);
        renderer?.domElement?.removeEventListener("webglcontextrestored", onContextRestored);
        scene.traverse((obj: unknown) => {
          const disposable = obj as {
            geometry?: { dispose?: () => void };
            material?: { dispose?: () => void } | Array<{ dispose?: () => void }>;
          };
          disposable.geometry?.dispose?.();
          if (Array.isArray(disposable.material)) {
            disposable.material.forEach((m) => m?.dispose?.());
          } else {
            disposable.material?.dispose?.();
          }
        });
        renderer?.dispose();
        if (renderer?.domElement && renderer.domElement.parentNode === hostRef) {
          hostRef.removeChild(renderer.domElement);
        }
      });
    }
  );

  return (
    <div
      ref={hostRef}
      aria-hidden="true"
      class="fixed inset-0 z-0 pointer-events-none select-none"
    />
  );
}
