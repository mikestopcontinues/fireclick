---
name: wasm-simd-audio-worklet
description: "WebAssembly SIMD DSP kernels inside browser AudioWorkletProcessor threads."
tags: ["wasm", "audio", "dsp"]
---

# wasm-simd-audio-worklet

Pre-allocate ring buffers outside process() to avoid allocations on the audio render thread.
