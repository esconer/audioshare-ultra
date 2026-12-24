import { createEffect, onCleanup } from "solid-js";
import * as THREE from "three";
import { PRESETS, type DirectionId, type PresetId } from "../data/content";

export interface AcousticField3DProps {
  preset: () => PresetId;
  direction: () => DirectionId;
  usbPlugged: () => boolean;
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

      const getSize = () => ({
        w: Math.max(240, container.clientWidth || 480),
        h: Math.max(180, container.clientHeight || 280),
      });

      const init = getSize();
      renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
      renderer.setSize(init.w, init.h, false);
      renderer.domElement.style.width = "100%";
      renderer.domElement.style.height = "100%";
      renderer.domElement.style.display = "block";
      container.innerHTML = "";
      container.appendChild(renderer.domElement);

      const scene = new THREE.Scene();
      const camera = new THREE.PerspectiveCamera(42, init.w / init.h, 0.1, 100);
      camera.position.set(0, 2.75, 7.6);
      camera.lookAt(0, -0.2, -0.4);

      const root = new THREE.Group();
      scene.add(root);

      // 22-row 3D OLED FFT acoustic terrain
      const ROWS = 22;
      const COLS = 72;
      const WIDTH = 11.4;
      const DEPTH = 6.8;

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
        const z = -DEPTH * 0.62 + rowNorm * DEPTH;
        const positions = new Float32Array(COLS * 3);
        const geo = new THREE.BufferGeometry();
        geo.setAttribute("position", new THREE.BufferAttribute(positions, 3));
        const mat = new THREE.LineBasicMaterial({
          color: 0x38e59a,
          transparent: true,
          opacity: 0.16 + rowNorm * 0.72,
        });
        const line = new THREE.Line(geo, mat);
        root.add(line);
        ridgeLines.push({ line, geo, mat, positions, rowNorm, z });
      }

      // Left transducer: PC Host wireframe core
      const pcCoreMat = new THREE.MeshBasicMaterial({
        color: 0x5caeff,
        wireframe: true,
        transparent: true,
        opacity: 0.72,
      });
      const pcCore = new THREE.Mesh(new THREE.IcosahedronGeometry(0.76, 1), pcCoreMat);
      pcCore.position.set(-3.9, 0.78, -0.4);
      root.add(pcCore);

      // Right transducer: Android Hero Halo dual gimbal
      const haloMat1 = new THREE.MeshBasicMaterial({
        color: 0x38e59a,
        wireframe: true,
        transparent: true,
        opacity: 0.75,
      });
      const haloRing1 = new THREE.Mesh(new THREE.TorusGeometry(0.74, 0.036, 10, 44), haloMat1);
      haloRing1.position.set(3.9, 0.78, -0.4);
      root.add(haloRing1);

      const haloMat2 = new THREE.MeshBasicMaterial({
        color: 0xff6833,
        transparent: true,
        opacity: 0.68,
      });
      const haloRing2 = new THREE.Mesh(new THREE.TorusGeometry(0.48, 0.016, 8, 44), haloMat2);
      haloRing2.position.set(3.9, 0.78, -0.4);
      root.add(haloRing2);

      // Physical USB tether beam (snaps apart on cord-pull failover)
      const USB_PTS = 40;
      const usbPos = new Float32Array(USB_PTS * 3);
      const usbGeo = new THREE.BufferGeometry();
      usbGeo.setAttribute("position", new THREE.BufferAttribute(usbPos, 3));
      const usbMat = new THREE.LineBasicMaterial({
        color: 0x5caeff,
        transparent: true,
        opacity: 0.95,
      });
      const usbLine = new THREE.Line(usbGeo, usbMat);
      root.add(usbLine);

      // Packet flow sparks
      const SPARKS = 110;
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
        color: 0xff6833,
        size: 0.095,
        transparent: true,
        opacity: 0.92,
      });
      const sparks = new THREE.Points(sparkGeo, sparkMat);
      root.add(sparks);

      let ptrX = 0;
      let ptrY = 0;
      let curX = 0;
      let curY = 0;
      let yankEnergy = 0;
      let lastYankTick = props.yankTick();

      const onPointerMove = (e: PointerEvent) => {
        const rect = container.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) return;
        ptrX = Math.max(-1, Math.min(1, ((e.clientX - rect.left) / rect.width - 0.5) * 2));
        ptrY = Math.max(-1, Math.min(1, ((e.clientY - rect.top) / rect.height - 0.5) * 2));
      };

      const onResize = () => {
        if (!renderer) return;
        const { w, h } = getSize();
        camera.aspect = w / h;
        camera.updateProjectionMatrix();
        renderer.setSize(w, h, false);
      };

      const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(onResize) : null;
      ro?.observe(container);
      container.addEventListener("pointermove", onPointerMove, { passive: true });
      window.addEventListener("resize", onResize);

      const clock = new THREE.Clock();
      let raf = 0;

      const cPrimary = new THREE.Color();
      const cSecondary = new THREE.Color();
      const cSignal = new THREE.Color("#ff6833");

      function frame() {
        if (!renderer) return;
        const dt = Math.min(clock.getDelta(), 0.05);
        const t = clock.elapsedTime;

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

        cPrimary.set(plugged ? "#5caeff" : "#38e59a");
        cSecondary.set(
          props.preset() === "audiophile"
            ? "#f5b841"
            : props.preset() === "gaming"
              ? "#5caeff"
              : "#38e59a"
        );

        pcCoreMat.color.copy(cPrimary);
        haloMat1.color.copy(plugged ? cPrimary : cSecondary);
        haloMat2.color.copy(cSignal);
        usbMat.color.copy(yankEnergy > 0.15 ? cSignal : cPrimary);
        sparkMat.color.copy(yankEnergy > 0.1 ? cSignal : cSecondary);

        const bassBoost = 1 + props.bass() / 11;
        const midBoost = 1 + props.mid() / 11;
        const airBoost = 1 + props.air() / 11;

        const speed = reducedMotion ? 0.08 : presetSpec.waveSpeed * (plugged ? 1.12 : 0.92);
        const freq = presetSpec.waveFreq;

        for (let r = 0; r < ROWS; r++) {
          const row = ridgeLines[r];
          const isFront = r >= ROWS - 4;
          row.mat.color.copy(
            yankEnergy > 0.25 && r % 3 === 0
              ? cSignal
              : isFront
                ? cSecondary
                : cPrimary
          );
          row.mat.opacity = 0.14 + row.rowNorm * 0.7;

          const pos = row.positions;
          for (let c = 0; c < COLS; c++) {
            const u = c / (COLS - 1);
            const x = (u - 0.5) * WIDTH;

            const lowW = Math.exp(-Math.pow((u - 0.22) * 4.2, 2)) * bassBoost;
            const midW = Math.exp(-Math.pow((u - 0.5) * 4.4, 2)) * midBoost;
            const airW = Math.exp(-Math.pow((u - 0.78) * 4.6, 2)) * airBoost;
            const eqEnv = 0.24 + (lowW + midW + airW) * 0.8;

            const edgeTaper = Math.sin(u * Math.PI);
            const w1 = Math.sin(u * Math.PI * freq * 2.1 - t * speed * 2.3 * flow + row.rowNorm * 3.6);
            const w2 = Math.cos(u * Math.PI * freq * 4.1 + t * speed * 1.4 - row.rowNorm * 4.8) * 0.4;
            const glitch = yankEnergy * Math.sin(u * 34 + t * 26 + r) * 0.58;

            const y =
              -0.98 +
              (Math.abs(w1 + w2) * 0.82 * presetSpec.waveAmp * eqEnv + glitch) * edgeTaper;

            pos[c * 3] = x;
            pos[c * 3 + 1] = y;
            pos[c * 3 + 2] = row.z;
          }
          row.geo.attributes.position.needsUpdate = true;
        }

        usbMat.opacity = plugged ? 0.94 : Math.max(0.1, yankEnergy * 0.9);
        for (let i = 0; i < USB_PTS; i++) {
          const u = i / (USB_PTS - 1);
          const x = -3.45 + u * 6.9;
          const midSplit = Math.abs(u - 0.5) < 0.12 && !plugged ? -1.15 : 0;
          const y = plugged
            ? 0.78 + Math.sin(u * Math.PI * 6 - t * 8.5 * flow) * 0.032
            : 0.78 - Math.sin(u * Math.PI) * (0.78 + yankEnergy * 0.95) + midSplit;
          usbPos[i * 3] = x;
          usbPos[i * 3 + 1] = y;
          usbPos[i * 3 + 2] = -0.4;
        }
        usbGeo.attributes.position.needsUpdate = true;

        for (let i = 0; i < SPARKS; i++) {
          sparkT[i] = (sparkT[i] + dt * (plugged ? 0.42 : 0.24) * flow + 1) % 1;
          const u = sparkT[i];
          const x = -3.45 + u * 6.9;
          const env = Math.sin(u * Math.PI);
          const burst = yankEnergy * sparkSpread[i] * 1.5;
          const y =
            0.78 +
            (plugged
              ? sparkSpread[i] * 0.07
              : Math.sin(u * Math.PI * 3 - t * 3 * flow) * 0.48 + sparkSpread[i] * 0.3) *
              env +
            burst;
          const z = -0.4 + sparkSpread[i] * (plugged ? 0.1 : 0.78) * env;
          sparkPos[i * 3] = x;
          sparkPos[i * 3 + 1] = y;
          sparkPos[i * 3 + 2] = z;
        }
        sparkGeo.attributes.position.needsUpdate = true;

        if (!reducedMotion) {
          pcCore.rotation.y = t * 0.45 * flow;
          pcCore.rotation.x = t * 0.22;
          haloRing1.rotation.z = t * 0.55 * flow;
          haloRing1.rotation.y = Math.sin(t * 0.6) * 0.42;
          haloRing2.rotation.x = t * 0.65;
          haloRing2.rotation.y = -t * 0.38;
        }

        curX += (ptrX - curX) * 0.06;
        curY += (ptrY - curY) * 0.06;
        camera.position.x = curX * 0.75;
        camera.position.y = 2.75 - curY * 0.35;
        camera.lookAt(0, -0.25, -0.4);

        renderer.render(scene, camera);
        raf = requestAnimationFrame(frame);
      }

      raf = requestAnimationFrame(frame);

      onCleanup(() => {
        cancelAnimationFrame(raf);
        ro?.disconnect();
        container.removeEventListener("pointermove", onPointerMove);
        window.removeEventListener("resize", onResize);
        renderer?.dispose();
      });
    }
  );

  return (
    <div
      ref={hostRef}
      aria-hidden="true"
      class="w-full h-full relative select-none"
    />
  );
}
