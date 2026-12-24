import { createEffect, onCleanup } from "solid-js";
import * as THREE from "three";
import { PRESETS, type DirectionId, type PresetId } from "../data/content";

export interface AcousticField3DProps {
  preset: () => PresetId;
  direction: () => DirectionId;
  usbPlugged: () => boolean;
  theme: () => "dark" | "light";
  bass: () => number;
  mid: () => number;
  air: () => number;
  yankTick: () => number;
}

const VERT_SHADER = /* glsl */ `
  uniform float uTime;
  uniform float uFreq;
  uniform float uAmp;
  uniform float uFlow;
  uniform float uBass;
  uniform float uMid;
  uniform float uAir;
  uniform float uYank;

  varying float vElevation;
  varying float vU;
  varying float vV;

  void main() {
    vU = uv.x;
    vV = uv.y;

    float lowW = exp(-pow((uv.x - 0.22) * 4.2, 2.0)) * uBass;
    float midW = exp(-pow((uv.x - 0.50) * 4.4, 2.0)) * uMid;
    float airW = exp(-pow((uv.x - 0.78) * 4.6, 2.0)) * uAir;
    float eqEnv = 0.28 + (lowW + midW + airW) * 0.72;

    float edgeX = sin(uv.x * 3.14159265);
    float edgeY = sin(uv.y * 3.14159265);
    float envelope = pow(edgeX, 0.75) * pow(edgeY, 0.55);

    float w1 = sin(uv.x * 6.28318 * uFreq - uTime * 2.1 * uFlow + uv.y * 4.2);
    float w2 = cos(uv.x * 12.5663 * uFreq + uTime * 1.35 - uv.y * 6.0) * 0.45;
    float w3 = sin((uv.x + uv.y) * 9.0 - uTime * 2.8 * uFlow) * 0.25;
    float shock = uYank * sin(uv.x * 34.0 + uTime * 24.0 + uv.y * 12.0) * 0.65;

    float elev = ((w1 + w2 + w3) * 0.62 * uAmp * eqEnv + shock) * envelope;
    vElevation = elev;

    vec3 pos = position;
    pos.z += elev;
    gl_Position = projectionMatrix * modelViewMatrix * vec4(pos, 1.0);
  }
`;

const FRAG_SHADER = /* glsl */ `
  uniform vec3 uColorA;
  uniform vec3 uColorB;
  uniform vec3 uColorSignal;
  uniform float uYank;
  uniform float uIsLight;

  varying float vElevation;
  varying float vU;
  varying float vV;

  void main() {
    float crest = smoothstep(-0.35, 0.85, vElevation);
    vec3 base = mix(uColorA, uColorB, clamp(vU * 0.75 + crest * 0.45, 0.0, 1.0));
    base = mix(base, uColorSignal, clamp(uYank * 0.85 + smoothstep(0.65, 1.15, vElevation) * 0.35, 0.0, 1.0));

    // Crisp harmonic contour lines across the 3D acoustic ribbon
    float gridY = abs(fract(vV * 18.0) - 0.5);
    float contour = 1.0 - smoothstep(0.0, 0.065, gridY);
    float edgeFade = sin(vU * 3.14159265) * sin(vV * 3.14159265);

    float fillAlpha = mix(0.22, 0.16, uIsLight) + crest * 0.22;
    float lineAlpha = contour * mix(0.68, 0.58, uIsLight);
    float alpha = clamp((fillAlpha + lineAlpha) * pow(edgeFade, 0.45), 0.0, 0.92);

    gl_FragColor = vec4(base, alpha);
  }
`;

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
        w: Math.max(280, container.clientWidth || 720),
        h: Math.max(220, container.clientHeight || 420),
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
      camera.position.set(0, 2.35, 8.2);
      camera.lookAt(0, -0.1, 0);

      const root = new THREE.Group();
      scene.add(root);

      // 1. Custom GLSL Harmonic Standing-Wave Acoustic Ribbon
      const ribbonGeo = new THREE.PlaneGeometry(13.2, 5.4, 112, 28);
      const ribbonUniforms = {
        uTime: { value: 0 },
        uFreq: { value: 2.2 },
        uAmp: { value: 0.85 },
        uFlow: { value: 1.0 },
        uBass: { value: 1.0 },
        uMid: { value: 1.0 },
        uAir: { value: 1.0 },
        uYank: { value: 0.0 },
        uIsLight: { value: 0.0 },
        uColorA: { value: new THREE.Color("#28E6A0") },
        uColorB: { value: new THREE.Color("#3CC8FF") },
        uColorSignal: { value: new THREE.Color("#FF6B35") },
      };
      const ribbonMat = new THREE.ShaderMaterial({
        vertexShader: VERT_SHADER,
        fragmentShader: FRAG_SHADER,
        uniforms: ribbonUniforms,
        transparent: true,
        depthWrite: false,
        side: THREE.DoubleSide,
      });
      const ribbon = new THREE.Mesh(ribbonGeo, ribbonMat);
      ribbon.rotation.x = -Math.PI * 0.42;
      ribbon.position.set(0, -0.75, 0.2);
      root.add(ribbon);

      // 2. Left Transducer: PC Host Acoustic Core
      const pcCoreGeo = new THREE.IcosahedronGeometry(0.76, 1);
      const pcCoreMat = new THREE.MeshBasicMaterial({
        color: 0x3cc8ff,
        wireframe: true,
        transparent: true,
        opacity: 0.72,
      });
      const pcCore = new THREE.Mesh(pcCoreGeo, pcCoreMat);
      pcCore.position.set(-4.1, 0.92, -0.35);
      root.add(pcCore);

      // 3. Right Transducer: Android Hero Halo Dual Gimbal
      const haloGeo1 = new THREE.TorusGeometry(0.76, 0.036, 12, 48);
      const haloMat1 = new THREE.MeshBasicMaterial({
        color: 0x28e6a0,
        wireframe: true,
        transparent: true,
        opacity: 0.78,
      });
      const haloRing1 = new THREE.Mesh(haloGeo1, haloMat1);
      haloRing1.position.set(4.1, 0.92, -0.35);
      root.add(haloRing1);

      const haloGeo2 = new THREE.TorusGeometry(0.48, 0.018, 8, 48);
      const haloMat2 = new THREE.MeshBasicMaterial({
        color: 0xff6b35,
        transparent: true,
        opacity: 0.75,
      });
      const haloRing2 = new THREE.Mesh(haloGeo2, haloMat2);
      haloRing2.position.set(4.1, 0.92, -0.35);
      root.add(haloRing2);

      // 4. Physical USB Tether Beam (snaps with recoil on cord-pull)
      const USB_PTS = 44;
      const usbPos = new Float32Array(USB_PTS * 3);
      const usbGeo = new THREE.BufferGeometry();
      usbGeo.setAttribute("position", new THREE.BufferAttribute(usbPos, 3));
      const usbMat = new THREE.LineBasicMaterial({
        color: 0x3cc8ff,
        transparent: true,
        opacity: 0.92,
      });
      const usbLine = new THREE.Line(usbGeo, usbMat);
      root.add(usbLine);

      // 5. Harmonic Audio Packet Stream
      const SPARKS = 150;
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
        color: 0x28e6a0,
        size: 0.085,
        transparent: true,
        opacity: 0.88,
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
      window.addEventListener("pointermove", onPointerMove, { passive: true });
      window.addEventListener("resize", onResize);

      const clock = new THREE.Clock();
      let raf = 0;

      const cA = new THREE.Color();
      const cB = new THREE.Color();
      const cSig = new THREE.Color();

      function frame() {
        if (!renderer) return;
        const dt = Math.min(clock.getDelta(), 0.05);
        const t = clock.elapsedTime;

        const isLight = props.theme() === "light";
        const plugged = props.usbPlugged();
        const presetSpec = PRESETS[props.preset()];
        const flow = props.direction() === "phone-to-pc" ? -1 : 1;

        const yTick = props.yankTick();
        if (yTick !== lastYankTick) {
          lastYankTick = yTick;
          yankEnergy = 1.0;
        }
        yankEnergy = Math.max(0, yankEnergy - dt * 1.55);

        // Adaptive Dual-Theme Palette (Obsidian Dark vs Studio Alabaster Light)
        if (isLight) {
          cA.set(props.preset() === "audiophile" ? "#B4690E" : "#0B6E50");
          cB.set(plugged ? "#165296" : "#0E8460");
          cSig.set("#C23B13");
        } else {
          cA.set(props.preset() === "audiophile" ? "#F5B841" : "#28E6A0");
          cB.set(plugged ? "#3CC8FF" : "#28E6A0");
          cSig.set("#FF6B35");
        }

        ribbonUniforms.uTime.value = reducedMotion ? t * 0.12 : t * presetSpec.waveSpeed * 0.72;
        ribbonUniforms.uFreq.value = presetSpec.waveFreq * 0.78;
        ribbonUniforms.uAmp.value = presetSpec.waveAmp * 1.15;
        ribbonUniforms.uFlow.value = flow;
        ribbonUniforms.uBass.value = 1 + props.bass() / 11;
        ribbonUniforms.uMid.value = 1 + props.mid() / 11;
        ribbonUniforms.uAir.value = 1 + props.air() / 11;
        ribbonUniforms.uYank.value = yankEnergy;
        ribbonUniforms.uIsLight.value = isLight ? 1.0 : 0.0;
        ribbonUniforms.uColorA.value.copy(cA);
        ribbonUniforms.uColorB.value.copy(cB);
        ribbonUniforms.uColorSignal.value.copy(cSig);

        pcCoreMat.color.copy(cB);
        haloMat1.color.copy(cA);
        haloMat2.color.copy(cSig);
        usbMat.color.copy(yankEnergy > 0.12 ? cSig : cB);
        sparkMat.color.copy(yankEnergy > 0.12 ? cSig : cA);

        // USB Tether Beam physics
        usbMat.opacity = plugged ? 0.92 : Math.max(0.08, yankEnergy * 0.88);
        for (let i = 0; i < USB_PTS; i++) {
          const u = i / (USB_PTS - 1);
          const x = -3.65 + u * 7.3;
          const midSplit = Math.abs(u - 0.5) < 0.12 && !plugged ? -1.15 : 0;
          const y = plugged
            ? 0.92 + Math.sin(u * Math.PI * 6 - t * 8.5 * flow) * 0.032
            : 0.92 - Math.sin(u * Math.PI) * (0.78 + yankEnergy * 1.0) + midSplit;
          usbPos[i * 3] = x;
          usbPos[i * 3 + 1] = y;
          usbPos[i * 3 + 2] = -0.35;
        }
        usbGeo.attributes.position.needsUpdate = true;

        // Streaming Packet Particles
        for (let i = 0; i < SPARKS; i++) {
          sparkT[i] = (sparkT[i] + dt * (plugged ? 0.44 : 0.25) * flow + 1) % 1;
          const u = sparkT[i];
          const x = -3.65 + u * 7.3;
          const env = Math.sin(u * Math.PI);
          const burst = yankEnergy * sparkSpread[i] * 1.65;
          const y =
            0.92 +
            (plugged
              ? sparkSpread[i] * 0.075
              : Math.sin(u * Math.PI * 3 - t * 3.1 * flow) * 0.52 + sparkSpread[i] * 0.34) *
              env +
            burst;
          const z = -0.35 + sparkSpread[i] * (plugged ? 0.12 : 0.85) * env;
          sparkPos[i * 3] = x;
          sparkPos[i * 3 + 1] = y;
          sparkPos[i * 3 + 2] = z;
        }
        sparkGeo.attributes.position.needsUpdate = true;

        if (!reducedMotion) {
          pcCore.rotation.y = t * 0.42 * flow;
          pcCore.rotation.x = t * 0.2;
          haloRing1.rotation.z = t * 0.5 * flow;
          haloRing1.rotation.y = Math.sin(t * 0.55) * 0.44;
          haloRing2.rotation.x = t * 0.65;
          haloRing2.rotation.y = -t * 0.35;
        }

        curX += (ptrX - curX) * 0.05;
        curY += (ptrY - curY) * 0.05;
        camera.position.x = curX * 0.8;
        camera.position.y = 2.35 - curY * 0.35;
        camera.lookAt(0, -0.15, 0);

        renderer.render(scene, camera);
        raf = requestAnimationFrame(frame);
      }

      raf = requestAnimationFrame(frame);

      onCleanup(() => {
        cancelAnimationFrame(raf);
        ro?.disconnect();
        window.removeEventListener("pointermove", onPointerMove);
        window.removeEventListener("resize", onResize);
        ribbonGeo.dispose();
        ribbonMat.dispose();
        pcCoreGeo.dispose();
        pcCoreMat.dispose();
        haloGeo1.dispose();
        haloMat1.dispose();
        haloGeo2.dispose();
        haloMat2.dispose();
        usbGeo.dispose();
        usbMat.dispose();
        sparkGeo.dispose();
        sparkMat.dispose();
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
