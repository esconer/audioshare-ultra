import { createEffect, onCleanup } from "solid-js";
import * as THREE from "three";
import { PRESETS, type DirectionId, type PresetId } from "../data/content";

export interface AcousticField3DProps {
  preset: () => PresetId;
  direction: () => DirectionId;
  usbPlugged: () => boolean;
  theme: () => "dark" | "light";
  bass: () => number; // -12..12
  mid: () => number; // -12..12
  air: () => number; // -12..12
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
        46,
        (container.clientWidth || window.innerWidth) /
          Math.max(1, container.clientHeight || window.innerHeight),
        0.1,
        100
      );
      camera.position.set(0, 3.3, 8.8);
      camera.lookAt(0, -0.35, -0.8);

      const root = new THREE.Group();
      scene.add(root);

      // === 1. 28-ROW 3D TOPOGRAPHIC FFT ACOUSTIC TERRAIN (Unknown Pleasures x Tektronix) ===
      const ROWS = 26;
      const COLS = 84;
      const WIDTH = 13.5;
      const DEPTH = 8.4;

      const ridgeLines: Array<{
        line: THREE.Line;
        geo: THREE.BufferGeometry;
        mat: THREE.LineBasicMaterial;
        positions: Float32Array;
        rowNorm: number;
        z: number;
      }> = [];

      for (let r = 0; r < ROWS; r++) {
        const rowNorm = r / (ROWS - 1);
        const z = -DEPTH * 0.65 + rowNorm * DEPTH;
        const positions = new Float32Array(COLS * 3);
        const geo = new THREE.BufferGeometry();
        geo.setAttribute("position", new THREE.BufferAttribute(positions, 3));
        const mat = new THREE.LineBasicMaterial({
          color: 0x00e599,
          transparent: true,
          opacity: 0.14 + rowNorm * 0.62,
        });
        const line = new THREE.Line(geo, mat);
        root.add(line);
        ridgeLines.push({ line, geo, mat, positions, rowNorm, z });
      }

      // === 2. LEFT TRANSDUCER: WIREFRAME PC HOST CORE ===
      const pcCoreMat = new THREE.MeshBasicMaterial({
        color: 0x38bdf8,
        wireframe: true,
        transparent: true,
        opacity: 0.55,
      });
      const pcCore = new THREE.Mesh(new THREE.IcosahedronGeometry(0.92, 1), pcCoreMat);
      pcCore.position.set(-4.6, 0.85, -0.5);
      root.add(pcCore);

      // === 3. RIGHT TRANSDUCER: ANDROID DOUBLE-GIMBAL HERO HALO ===
      const haloMat1 = new THREE.MeshBasicMaterial({
        color: 0x00e599,
        wireframe: true,
        transparent: true,
        opacity: 0.6,
      });
      const haloRing1 = new THREE.Mesh(new THREE.TorusGeometry(0.88, 0.04, 10, 48), haloMat1);
      haloRing1.position.set(4.6, 0.85, -0.5);
      root.add(haloRing1);

      const haloMat2 = new THREE.MeshBasicMaterial({
        color: 0xff4d00,
        transparent: true,
        opacity: 0.55,
      });
      const haloRing2 = new THREE.Mesh(new THREE.TorusGeometry(0.58, 0.018, 8, 48), haloMat2);
      haloRing2.position.set(4.6, 0.85, -0.5);
      root.add(haloRing2);

      // === 4. PHYSICAL USB TETHER BEAM (SNAPS APART ON CORD-PULL FAILOVER!) ===
      const USB_PTS = 44;
      const usbPos = new Float32Array(USB_PTS * 3);
      const usbGeo = new THREE.BufferGeometry();
      usbGeo.setAttribute("position", new THREE.BufferAttribute(usbPos, 3));
      const usbMat = new THREE.LineBasicMaterial({
        color: 0x38bdf8,
        transparent: true,
        opacity: 0.92,
      });
      const usbLine = new THREE.Line(usbGeo, usbMat);
      root.add(usbLine);

      // === 5. STREAMING PACKET SPARKS (BURST ON CORD-PULL) ===
      const SPARKS = 140;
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
        size: 0.09,
        transparent: true,
        opacity: 0.85,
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

      const cPrimary = new THREE.Color();
      const cSecondary = new THREE.Color();
      const cSignal = new THREE.Color();

      function frame() {
        if (!renderer) return;
        const dt = Math.min(clock.getDelta(), 0.05);
        const t = clock.elapsedTime;

        const isLight = props.theme() === "light";
        const plugged = props.usbPlugged();
        const presetSpec = PRESETS[props.preset()];
        const dir = props.direction();
        const flow = dir === "phone-to-pc" ? -1 : 1;

        const yTick = props.yankTick();
        if (yTick !== lastYankTick) {
          lastYankTick = yTick;
          yankEnergy = 1.0;
        }
        yankEnergy = Math.max(0, yankEnergy - dt * 1.65);

        // Palette adapts cleanly to Anechoic Dark vs Braun Technical Paper Light
        if (isLight) {
          cPrimary.set(plugged ? "#0070a8" : "#008a5c");
          cSecondary.set("#111315");
          cSignal.set("#e04400");
        } else {
          cPrimary.set(plugged ? "#38bdf8" : "#00e599");
          cSecondary.set(presetSpec.primaryHex);
          cSignal.set("#ff4d00");
        }

        pcCoreMat.color.copy(cPrimary);
        haloMat1.color.copy(plugged ? cPrimary : cSecondary);
        haloMat2.color.copy(cSignal);
        usbMat.color.copy(yankEnergy > 0.15 ? cSignal : cPrimary);
        sparkMat.color.copy(yankEnergy > 0.1 ? cSignal : cPrimary);

        // Direct-Drag 3-Band EQ physically warps Low (left), Mid (center), Air (right) zones!
        const bassBoost = 1 + props.bass() / 11;
        const midBoost = 1 + props.mid() / 11;
        const airBoost = 1 + props.air() / 11;

        const speed = reducedMotion ? 0.12 : presetSpec.waveSpeed * (plugged ? 1.15 : 0.92);
        const freq = presetSpec.waveFreq;

        // Update 26-row 3D Acoustic Terrain
        for (let r = 0; r < ROWS; r++) {
          const row = ridgeLines[r];
          const isFront = r >= ROWS - 4;
          row.mat.color.copy(
            yankEnergy > 0.25 && r % 3 === 0
              ? cSignal
              : isFront
                ? cPrimary
                : isLight
                  ? cSecondary
                  : cPrimary
          );
          row.mat.opacity = isLight
            ? 0.08 + row.rowNorm * 0.42
            : 0.09 + row.rowNorm * 0.56;

          const pos = row.positions;
          for (let c = 0; c < COLS; c++) {
            const u = c / (COLS - 1); // 0..1 across screen
            const x = (u - 0.5) * WIDTH;

            // Spatial EQ envelope across X: Low (left), Mid (center), Air (right)
            const lowW = Math.exp(-Math.pow((u - 0.22) * 4.2, 2)) * bassBoost;
            const midW = Math.exp(-Math.pow((u - 0.5) * 4.4, 2)) * midBoost;
            const airW = Math.exp(-Math.pow((u - 0.78) * 4.6, 2)) * airBoost;
            const eqEnv = 0.22 + (lowW + midW + airW) * 0.85;

            const edgeTaper = Math.sin(u * Math.PI);
            const w1 = Math.sin(u * Math.PI * freq * 2.1 - t * speed * 2.3 * flow + row.rowNorm * 3.8);
            const w2 = Math.cos(u * Math.PI * freq * 4.2 + t * speed * 1.4 - row.rowNorm * 5.2) * 0.42;
            const glitch = yankEnergy * Math.sin(u * 38 + t * 28 + r) * 0.65;

            const y =
              -1.15 +
              (Math.abs(w1 + w2) * 0.92 * presetSpec.waveAmp * eqEnv + glitch) * edgeTaper;

            pos[c * 3] = x;
            pos[c * 3 + 1] = y;
            pos[c * 3 + 2] = row.z;
          }
          row.geo.attributes.position.needsUpdate = true;
        }

        // Update Physical USB Tether Beam (locks straight when plugged; recoils & drops on yank!)
        usbMat.opacity = plugged ? 0.9 : Math.max(0.08, yankEnergy * 0.9);
        for (let i = 0; i < USB_PTS; i++) {
          const u = i / (USB_PTS - 1);
          const x = -4.2 + u * 8.4;
          const midSplit = Math.abs(u - 0.5) < 0.12 && !plugged ? -1.4 : 0;
          const y = plugged
            ? 0.85 + Math.sin(u * Math.PI * 6 - t * 9 * flow) * 0.035
            : 0.85 - Math.sin(u * Math.PI) * (0.9 + yankEnergy * 1.1) + midSplit;
          usbPos[i * 3] = x;
          usbPos[i * 3 + 1] = y;
          usbPos[i * 3 + 2] = -0.5;
        }
        usbGeo.attributes.position.needsUpdate = true;

        // Update Streaming Packet Sparks
        for (let i = 0; i < SPARKS; i++) {
          sparkT[i] = (sparkT[i] + dt * (plugged ? 0.42 : 0.24) * flow + 1) % 1;
          const u = sparkT[i];
          const x = -4.2 + u * 8.4;
          const env = Math.sin(u * Math.PI);
          const burst = yankEnergy * sparkSpread[i] * 1.8;
          const y =
            0.85 +
            (plugged ? sparkSpread[i] * 0.08 : Math.sin(u * Math.PI * 3 - t * 3 * flow) * 0.55 + sparkSpread[i] * 0.35) *
              env +
            burst;
          const z = -0.5 + sparkSpread[i] * (plugged ? 0.12 : 0.9) * env;
          sparkPos[i * 3] = x;
          sparkPos[i * 3 + 1] = y;
          sparkPos[i * 3 + 2] = z;
        }
        sparkGeo.attributes.position.needsUpdate = true;

        // Rotate geometric transducers
        if (!reducedMotion) {
          pcCore.rotation.y = t * 0.45 * flow;
          pcCore.rotation.x = t * 0.22;
          haloRing1.rotation.z = t * 0.55 * flow;
          haloRing1.rotation.y = Math.sin(t * 0.6) * 0.45;
          haloRing2.rotation.x = t * 0.7;
          haloRing2.rotation.y = -t * 0.4;
        }

        // Smooth camera orbit driven by pointer + scroll
        curX += (ptrX - curX) * 0.05;
        curY += (ptrY - curY) * 0.05;
        const narrow = window.innerWidth < 768;
        camera.position.x = curX * 0.9 + Math.sin(scrollRatio * Math.PI) * 1.6;
        camera.position.y = 3.2 - curY * 0.45 + scrollRatio * 1.4;
        camera.position.z = (narrow ? 12.6 : 8.8) - scrollRatio * 1.2;
        camera.lookAt(0, -0.45, -0.6);

        renderer.render(scene, camera);
        raf = requestAnimationFrame(frame);
      }

      raf = requestAnimationFrame(frame);

      onCleanup(() => {
        cancelAnimationFrame(raf);
        window.removeEventListener("pointermove", onPointerMove);
        window.removeEventListener("scroll", onScroll);
        window.removeEventListener("resize", onResize);
        renderer?.dispose();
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
