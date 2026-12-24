import { createEffect, onCleanup } from "solid-js";
import * as THREE from "three";
import { PRESETS, type DirectionId, type PresetId } from "../data/content";

export interface AcousticBridge3DProps {
  preset: () => PresetId;
  direction: () => DirectionId;
  theme: () => "dark" | "light";
  bass: () => number; // -12..12
  mid: () => number; // -12..12
  air: () => number; // -12..12
  pulseTick: () => number;
}

export function AcousticBridge3D(props: AcousticBridge3DProps) {
  let hostRef!: HTMLDivElement;

  createEffect(() => undefined, () => {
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
    renderer.setSize(container.clientWidth || window.innerWidth, container.clientHeight || window.innerHeight);
    renderer.toneMapping = THREE.ACESFilmicToneMapping;
    renderer.toneMappingExposure = 1.15;
    container.innerHTML = "";
    container.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(
      42,
      (container.clientWidth || window.innerWidth) / Math.max(1, container.clientHeight || window.innerHeight),
      0.1,
      100
    );
    camera.position.set(0, 1.35, 9.2);

    // Lighting
    const ambient = new THREE.AmbientLight(0x94a3b8, 0.9);
    scene.add(ambient);

    const keyLight = new THREE.DirectionalLight(0x38bdf8, 1.6);
    keyLight.position.set(-5, 6, 5);
    scene.add(keyLight);

    const rimLight = new THREE.DirectionalLight(0x34d399, 1.8);
    rimLight.position.set(5, 4, -3);
    scene.add(rimLight);

    const centerGlow = new THREE.PointLight(0x34d399, 3.2, 14);
    centerGlow.position.set(0, 0.4, 1.4);
    scene.add(centerGlow);

    // Studio acoustic grid floor
    const gridFloor = new THREE.GridHelper(32, 32, 0x1e293b, 0x0f172a);
    gridFloor.position.y = -2.35;
    (gridFloor.material as THREE.Material).transparent = true;
    (gridFloor.material as THREE.Material).opacity = 0.45;
    scene.add(gridFloor);

    // Root rig for gentle parallax & scroll choreography
    const rig = new THREE.Group();
    rig.position.y = -0.35;
    scene.add(rig);

    // Shared PBR Chassis Materials
    const chassisMat = new THREE.MeshStandardMaterial({
      color: 0x0f172a,
      metalness: 0.72,
      roughness: 0.28,
    });
    const trimMat = new THREE.MeshStandardMaterial({
      color: 0x1e293b,
      metalness: 0.85,
      roughness: 0.2,
    });
    const screenMat = new THREE.MeshStandardMaterial({
      color: 0x070d19,
      emissive: 0x0d2738,
      emissiveIntensity: 0.85,
      metalness: 0.2,
      roughness: 0.15,
    });
    const accentEmissiveMat = new THREE.MeshStandardMaterial({
      color: 0x34d399,
      emissive: 0x34d399,
      emissiveIntensity: 1.8,
      roughness: 0.2,
    });
    const cyanEmissiveMat = new THREE.MeshStandardMaterial({
      color: 0x38bdf8,
      emissive: 0x38bdf8,
      emissiveIntensity: 1.7,
      roughness: 0.2,
    });

    // === LEFT MONOLITH: 3D PC STUDIO CONSOLE ===
    const pcGroup = new THREE.Group();
    pcGroup.position.set(-3.45, 0.15, 0);
    pcGroup.rotation.y = 0.34;
    rig.add(pcGroup);

    const pcBody = new THREE.Mesh(new THREE.BoxGeometry(2.45, 1.55, 0.18), chassisMat);
    pcGroup.add(pcBody);

    const pcScreen = new THREE.Mesh(new THREE.BoxGeometry(2.26, 1.32, 0.04), screenMat);
    pcScreen.position.z = 0.09;
    pcGroup.add(pcScreen);

    const pcStand = new THREE.Mesh(new THREE.BoxGeometry(0.9, 0.12, 0.55), trimMat);
    pcStand.position.set(0, -0.92, -0.05);
    pcGroup.add(pcStand);

    const pcNeck = new THREE.Mesh(new THREE.BoxGeometry(0.24, 0.22, 0.12), trimMat);
    pcNeck.position.set(0, -0.82, -0.05);
    pcGroup.add(pcNeck);

    const pcLedStrip = new THREE.Mesh(new THREE.BoxGeometry(2.1, 0.035, 0.03), accentEmissiveMat);
    pcLedStrip.position.set(0, 0.69, 0.1);
    pcGroup.add(pcLedStrip);

    // 12 Real-time 3D VU bars on PC screen face
    const pcBars: THREE.Mesh[] = [];
    const barGeo = new THREE.BoxGeometry(0.11, 0.65, 0.05);
    for (let i = 0; i < 12; i++) {
      const mat = i > 8 ? cyanEmissiveMat : accentEmissiveMat;
      const bar = new THREE.Mesh(barGeo, mat);
      bar.position.set(-0.88 + i * 0.16, -0.05, 0.14);
      pcGroup.add(bar);
      pcBars.push(bar);
    }

    // === RIGHT MONOLITH: 3D ANDROID HANDSET + HERO HALO VU ===
    const phoneGroup = new THREE.Group();
    phoneGroup.position.set(3.45, 0.1, 0.25);
    phoneGroup.rotation.y = -0.38;
    rig.add(phoneGroup);

    const phoneBody = new THREE.Mesh(new THREE.BoxGeometry(1.18, 2.28, 0.14), chassisMat);
    phoneGroup.add(phoneBody);

    const phoneScreen = new THREE.Mesh(new THREE.BoxGeometry(1.04, 2.1, 0.03), screenMat);
    phoneScreen.position.z = 0.07;
    phoneGroup.add(phoneScreen);

    // 3D Hero Halo VU Torus
    const haloRing = new THREE.Mesh(new THREE.TorusGeometry(0.36, 0.022, 16, 64), accentEmissiveMat);
    haloRing.position.set(0, 0.22, 0.11);
    phoneGroup.add(haloRing);

    const outerHaloRing = new THREE.Mesh(
      new THREE.TorusGeometry(0.46, 0.01, 12, 64),
      cyanEmissiveMat
    );
    outerHaloRing.position.set(0, 0.22, 0.1);
    phoneGroup.add(outerHaloRing);

    // 24 radial Halo VU ticks around the Android Hero ring
    const haloTicks: THREE.Mesh[] = [];
    const tickGeo = new THREE.BoxGeometry(0.024, 0.11, 0.025);
    for (let i = 0; i < 24; i++) {
      const angle = (i / 24) * Math.PI * 2;
      const tick = new THREE.Mesh(tickGeo, i % 3 === 0 ? cyanEmissiveMat : accentEmissiveMat);
      tick.position.set(Math.cos(angle) * 0.42, 0.22 + Math.sin(angle) * 0.42, 0.115);
      tick.rotation.z = angle - Math.PI / 2;
      phoneGroup.add(tick);
      haloTicks.push(tick);
    }

    // === CENTER: 3-STRAND 3D ACOUSTIC HARMONIC RIBBONS ===
    const SEGMENTS = 96;
    const ribbonConfigs = [
      { yOffset: 0.22, zOffset: 0.0, phase: 0, color: 0x34d399, opacity: 0.92 },
      { yOffset: 0.0, zOffset: 0.28, phase: 1.4, color: 0x38bdf8, opacity: 0.85 },
      { yOffset: -0.22, zOffset: -0.24, phase: 2.8, color: 0xa7f3d0, opacity: 0.6 },
    ];

    const ribbons = ribbonConfigs.map((cfg) => {
      const positions = new Float32Array(SEGMENTS * 3);
      const geo = new THREE.BufferGeometry();
      geo.setAttribute("position", new THREE.BufferAttribute(positions, 3));
      const mat = new THREE.LineBasicMaterial({
        color: cfg.color,
        transparent: true,
        opacity: cfg.opacity,
      });
      const line = new THREE.Line(geo, mat);
      rig.add(line);
      return { line, geo, mat, positions, cfg };
    });

    // Dedicated Dual-Tier USB Fiber Beam (visible strongly in dual-tier / gaming)
    const usbPositions = new Float32Array(48 * 3);
    const usbGeo = new THREE.BufferGeometry();
    usbGeo.setAttribute("position", new THREE.BufferAttribute(usbPositions, 3));
    const usbMat = new THREE.LineBasicMaterial({
      color: 0x38bdf8,
      transparent: true,
      opacity: 0.35,
    });
    const usbBeam = new THREE.Line(usbGeo, usbMat);
    rig.add(usbBeam);

    // === 200 ADDITIVE 3D AUDIO PACKET PARTICLES ===
    const PARTICLE_COUNT = 200;
    const pPositions = new Float32Array(PARTICLE_COUNT * 3);
    const pOffsets = new Float32Array(PARTICLE_COUNT);
    const pLanes = new Float32Array(PARTICLE_COUNT);
    const pSpeeds = new Float32Array(PARTICLE_COUNT);

    for (let i = 0; i < PARTICLE_COUNT; i++) {
      pOffsets[i] = Math.random();
      pLanes[i] = (Math.random() - 0.5) * 1.1;
      pSpeeds[i] = 0.55 + Math.random() * 0.85;
    }

    const particleGeo = new THREE.BufferGeometry();
    particleGeo.setAttribute("position", new THREE.BufferAttribute(pPositions, 3));
    const particleMat = new THREE.PointsMaterial({
      color: 0x38bdf8,
      size: 0.09,
      transparent: true,
      opacity: 0.88,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const particles = new THREE.Points(particleGeo, particleMat);
    rig.add(particles);

    // Subtle ambient acoustic resonance rings in the background
    const bgRing1 = new THREE.Mesh(
      new THREE.TorusGeometry(4.8, 0.012, 12, 96),
      new THREE.MeshBasicMaterial({ color: 0x38bdf8, transparent: true, opacity: 0.14 })
    );
    bgRing1.rotation.x = Math.PI * 0.42;
    bgRing1.position.y = -0.4;
    rig.add(bgRing1);

    const bgRing2 = new THREE.Mesh(
      new THREE.TorusGeometry(6.2, 0.01, 12, 96),
      new THREE.MeshBasicMaterial({ color: 0x34d399, transparent: true, opacity: 0.1 })
    );
    bgRing2.rotation.x = Math.PI * 0.48;
    bgRing2.rotation.y = 0.25;
    bgRing2.position.y = -0.7;
    rig.add(bgRing2);

    // Pointer parallax & scroll tracking
    let targetPtrX = 0;
    let targetPtrY = 0;
    let curPtrX = 0;
    let curPtrY = 0;
    let scrollProgress = 0;
    let pulseEnergy = 0;
    let lastPulseTick = props.pulseTick();

    const onPointerMove = (e: PointerEvent) => {
      targetPtrX = (e.clientX / Math.max(1, window.innerWidth) - 0.5) * 2;
      targetPtrY = (e.clientY / Math.max(1, window.innerHeight) - 0.5) * 2;
    };

    const onScroll = () => {
      const maxScroll = Math.max(1, document.documentElement.scrollHeight - window.innerHeight);
      scrollProgress = Math.min(1, Math.max(0, window.scrollY / maxScroll));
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
    let rafId = 0;

    const primaryColor = new THREE.Color();
    const secondaryColor = new THREE.Color();

    function animate() {
      if (!renderer) return;
      const dt = Math.min(clock.getDelta(), 0.05);
      const t = clock.elapsedTime;

      const presetSpec = PRESETS[props.preset()];
      const dir = props.direction();
      const isLight = props.theme() === "light";

      // Trigger ripple energy when user clicks a Patchbay module or preset
      const tickNow = props.pulseTick();
      if (tickNow !== lastPulseTick) {
        lastPulseTick = tickNow;
        pulseEnergy = 1.0;
      }
      pulseEnergy = Math.max(0, pulseEnergy - dt * 1.9);

      // Theme-reactive 3D lighting & materials
      chassisMat.color.setHex(isLight ? 0xd6d5cc : 0x0f172a);
      chassisMat.metalness = isLight ? 0.35 : 0.72;
      chassisMat.roughness = isLight ? 0.42 : 0.28;
      trimMat.color.setHex(isLight ? 0xbab9af : 0x1e293b);
      screenMat.color.setHex(isLight ? 0x111827 : 0x070d19);
      ambient.intensity = isLight ? 1.55 : 0.88;
      (gridFloor.material as THREE.Material).opacity = isLight ? 0.16 : 0.42;

      primaryColor.set(presetSpec.primaryHex);
      secondaryColor.set(presetSpec.secondaryHex);

      accentEmissiveMat.color.copy(primaryColor);
      accentEmissiveMat.emissive.copy(primaryColor);
      cyanEmissiveMat.color.copy(secondaryColor);
      cyanEmissiveMat.emissive.copy(secondaryColor);
      centerGlow.color.copy(primaryColor);
      centerGlow.intensity = (isLight ? 1.8 : 3.1) + pulseEnergy * 2.5;
      particleMat.color.copy(secondaryColor);
      particleMat.blending = isLight ? THREE.NormalBlending : THREE.AdditiveBlending;

      // EQ modulation (-12..+12 dB mapped cleanly)
      const bassGain = 1 + props.bass() / 14;
      const midGain = 1 + props.mid() / 16;
      const airGain = 1 + props.air() / 14;

      const flowSign = dir === "phone-to-pc" ? -1 : 1;
      const speed = reducedMotion ? 0.15 : presetSpec.waveSpeed;

      // Update 3 harmonic 3D ribbons spanning PC (-2.4) <-> Phone (+2.4)
      ribbons.forEach(({ geo, mat, positions, cfg }, idx) => {
        mat.color.copy(idx === 0 ? primaryColor : idx === 1 ? secondaryColor : primaryColor);
        const amp = presetSpec.waveAmp * (idx === 0 ? bassGain : idx === 1 ? midGain : airGain);
        const freq = presetSpec.waveFreq * (1 + idx * 0.45);

        for (let i = 0; i < SEGMENTS; i++) {
          const u = i / (SEGMENTS - 1); // 0..1
          const x = -2.45 + u * 4.9;
          const envelope = Math.sin(u * Math.PI); // pin smoothly to both monoliths
          const wave1 = Math.sin(u * Math.PI * freq - t * speed * 2.2 * flowSign + cfg.phase);
          const wave2 = Math.cos(u * Math.PI * (freq * 1.9) + t * speed * 1.4 + idx) * 0.35 * airGain;
          const y = cfg.yOffset + (wave1 + wave2) * amp * 0.58 * envelope * (1 + pulseEnergy * 0.45);
          const z = cfg.zOffset + Math.cos(u * Math.PI * 2 - t * speed + cfg.phase) * 0.35 * envelope;

          positions[i * 3] = x;
          positions[i * 3 + 1] = y;
          positions[i * 3 + 2] = z;
        }
        geo.attributes.position.needsUpdate = true;
      });

      // Update USB Fiber Beam (prominent in Dual-Tier & Gaming)
      usbMat.opacity = dir === "dual-tier" ? 0.92 : props.preset() === "gaming" ? 0.58 : 0.2;
      usbMat.color.copy(secondaryColor);
      for (let i = 0; i < 48; i++) {
        const u = i / 47;
        const x = -2.45 + u * 4.9;
        const sag = -0.88 - Math.sin(u * Math.PI) * (dir === "dual-tier" ? 0.22 : 0.45);
        usbPositions[i * 3] = x;
        usbPositions[i * 3 + 1] = sag;
        usbPositions[i * 3 + 2] = 0.15;
      }
      usbGeo.attributes.position.needsUpdate = true;

      // Update 200 streaming 3D audio packet particles
      for (let i = 0; i < PARTICLE_COUNT; i++) {
        const isUsbParticle = dir === "dual-tier" && i % 3 === 0;
        const step = dt * 0.26 * speed * pSpeeds[i] * (isUsbParticle ? 1.7 : 1);
        pOffsets[i] = (pOffsets[i] + step * flowSign + 1) % 1;
        const u = pOffsets[i];
        const x = -2.45 + u * 4.9;
        const env = Math.sin(u * Math.PI);

        if (isUsbParticle) {
          pPositions[i * 3] = x;
          pPositions[i * 3 + 1] = -0.88 - env * 0.22 + Math.sin(t * 8 + i) * 0.03;
          pPositions[i * 3 + 2] = 0.16;
        } else {
          const lane = pLanes[i];
          const y =
            Math.sin(u * Math.PI * presetSpec.waveFreq - t * speed * 2.2 * flowSign + lane * 2.4) *
              presetSpec.waveAmp *
              0.55 *
              bassGain *
              env +
            lane * 0.32 * env;
          const z = Math.cos(u * Math.PI * 2 + lane * 3) * 0.52 * env;
          pPositions[i * 3] = x;
          pPositions[i * 3 + 1] = y;
          pPositions[i * 3 + 2] = z;
        }
      }
      particleGeo.attributes.position.needsUpdate = true;

      // Animate 3D PC VU Bars
      pcBars.forEach((bar, idx) => {
        const bandMult = idx < 4 ? bassGain : idx < 8 ? midGain : airGain;
        const level =
          0.28 +
          0.65 * Math.abs(Math.sin(t * (2.6 + idx * 0.35) + idx * 0.7)) * bandMult +
          pulseEnergy * 0.35;
        bar.scale.y = Math.max(0.18, Math.min(1.45, level));
      });

      // Animate Android 3D Hero Halo VU Ring & radial ticks
      haloRing.rotation.z = t * 0.5 * flowSign;
      outerHaloRing.rotation.z = -t * 0.35 * flowSign;
      const haloScale = 1 + Math.sin(t * 3.2) * 0.04 * bassGain + pulseEnergy * 0.14;
      haloRing.scale.setScalar(haloScale);
      haloTicks.forEach((tick, i) => {
        const pulse = 0.45 + 0.85 * Math.abs(Math.sin(t * 4.2 + i * 0.45)) * midGain;
        tick.scale.y = Math.max(0.35, Math.min(1.65, pulse));
      });

      // Subtle floating monolith motion
      if (!reducedMotion) {
        pcGroup.position.y = 0.15 + Math.sin(t * 0.9) * 0.09;
        phoneGroup.position.y = 0.1 + Math.cos(t * 1.1) * 0.11;
        bgRing1.rotation.z = t * 0.08;
        bgRing2.rotation.z = -t * 0.06;
      }

      // Smooth pointer parallax + scroll camera choreography
      curPtrX += (targetPtrX - curPtrX) * 0.06;
      curPtrY += (targetPtrY - curPtrY) * 0.06;

      // Responsive camera framing so mobile sees the full bridge cleanly
      const isNarrow = window.innerWidth < 768;
      const baseZ = isNarrow ? 14.2 : 9.9;
      const targetCamX = curPtrX * 0.65 + Math.sin(scrollProgress * Math.PI * 1.2) * 1.4;
      const targetCamY = 0.72 - curPtrY * 0.32 + scrollProgress * 1.2;
      const targetCamZ = baseZ - scrollProgress * 1.3;

      camera.position.x += (targetCamX - camera.position.x) * 0.06;
      camera.position.y += (targetCamY - camera.position.y) * 0.06;
      camera.position.z += (targetCamZ - camera.position.z) * 0.06;
      camera.lookAt(0, -0.1 - scrollProgress * 0.3, 0);

      rig.rotation.y = curPtrX * 0.09;
      rig.rotation.x = curPtrY * 0.04;

      renderer.render(scene, camera);
      rafId = requestAnimationFrame(animate);
    }

    rafId = requestAnimationFrame(animate);

    onCleanup(() => {
      cancelAnimationFrame(rafId);
      window.removeEventListener("pointermove", onPointerMove);
      window.removeEventListener("scroll", onScroll);
      window.removeEventListener("resize", onResize);
      renderer?.dispose();
    });
  });

  return (
    <div
      ref={hostRef}
      aria-hidden="true"
      class="fixed inset-0 z-0 pointer-events-none select-none opacity-95"
    />
  );
}
