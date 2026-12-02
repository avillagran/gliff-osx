# Architecture

`gliff-osx` implements the server side of the [Gliff](https://github.com/omacom/gliff)
v1 wire protocol natively on macOS 12.3+ (Apple Silicon and Intel), speaking to an
unmodified Linux `gliff` client over SSH.

## Video pipeline

```
ScreenCaptureKit SCStream (IOSurface-backed CVPixelBuffer, 32BGRA)
        │
        ▼  zero-copy CVMetalTextureCache view (Arc<PixelBufferHandle>)
Metal Compute Shader (shaders/split.metal :: split_avc444)
        │  exact MSL port of gliff-vk's split.comp (BT.709 limited range)
        ├──► main NV12 CVPixelBufferPool ──► VideoToolbox H.264 HW (High, CABAC)
        └──► aux  NV12 CVPixelBufferPool ──► VideoToolbox H.264 HW (High, CABAC)
                                                  │
                                                  ▼  AVCC -> Annex-B + SPS/PPS
                                          Gliff v1 frame writer (CBOR + raw payload)
```

- **Zero-copy GPU path (default):** Capture (`ScreenCaptureKit`), 4:4:4 chroma
  splitting (`shaders/split.metal`), and hardware H.264 encoding (`VideoToolbox`)
  all operate directly on `IOSurface`-backed `CVPixelBuffer`s mapped into Metal
  through `CVMetalTextureCache` with zero CPU pixel copies.
- **Event-driven capture:** `SCStream` delivers frames only when display contents
  change (via GCD serial queue callbacks), keeping idle CPU usage near zero.
- **3-slot NV12 surface pool:** A `CVPixelBufferPool` (`kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange`)
  reuses GPU surfaces across frames without per-frame allocations.
- **Low-latency VideoToolbox config:** `RealTime = true`, `AllowFrameReordering = false`
  (zero B-frames), `H264_High_AutoLevel`, `CABAC`, BT.709 color tags, and
  in-band SPS/PPS injection on every IDR keyframe.
- **CPU fallback:** If hardware VideoToolbox is unavailable (e.g., headless VMs)
  or `--video cpu` is passed, `gliff-osx` locks the `CVPixelBuffer` read-only and
  encodes through upstream `gliff-sw` (OpenH264).

## Shared capture hub & mixed-DPI multi-monitor compositing

`src/capture.rs` keeps two process-wide singletons:

- **`SharedDevice`:** One `MTLDevice`, `MTLCommandQueue`, compiled `split.metal`
  compute pipelines, and `CVMetalTextureCache`.
- **`SharedFeed` hub:** At most one `SCStream` per `CGDirectDisplayID`. Frames
  are fanned out to every subscribed client session as `Arc<PixelBufferHandle>`.
- **Combined virtual desktop (`all@mac`):** Subscribes to every active display
  and composites dirty display surfaces onto one `IOSurface`-backed bounding-box
  BGRA `CVPixelBuffer` using the `blit_composite` Metal kernel (handling mixed
  Retina 2× + external 1× displays smoothly in global point space).

## TCC permissions & `.app` bundle (`--install`)

macOS TCC (Transparency, Consent, and Control) grants **Screen Recording** and
**Accessibility** permissions to an app identity. Bare CLI binaries frequently
lose TCC grants across upgrades or inherit the terminal emulator's identity.

`gliff-osx --install` packages the binary into `/Applications/GliffOSX.app`
(`LSUIElement = true`, bundle ID `com.avillagran.gliff-osx`), ad-hoc signs it
(`codesign --force --deep --sign -`), and registers a per-user `LaunchAgent`
(`LimitLoadToSessionType = Aqua`) so `gliff-osx` always launches inside the
interactive GUI session with full access to `ScreenCaptureKit`, `Metal`,
`VideoToolbox`, `CGEventPost`, `NSPasteboard`, and `CFUserNotification`.

## Embedded SSH server & native key approval

`src/ssh_server.rs` embeds a pure-Rust `russh` server (public-key auth only; no
interactive shells, no port forwarding). Unknown keys that prove possession of
their private key trigger a native `CFUserNotificationDisplayAlert` on the Mac
showing source IP, SSH username, key algorithm, and SHA-256 fingerprint. The
alert defaults to **Deny** (Enter/Return denies), auto-denies in 45 seconds,
serializes concurrent prompts, and caches denials for 60 seconds.

## Deliberate trade-offs

- **No audio yet:** Matches upstream Gliff v1 (video, cursor, keyboard, mouse,
  and clipboard).
- **Physical desktop mirroring only:** Mirrors attached macOS displays (or virtual
  displays created by macOS dummy-display drivers).
- **User-session LaunchAgent:** ScreenCaptureKit requires an active unlocked user
  GUI session (`Aqua`), so `gliff-osx` runs after login rather than at the
  pre-login FileVault screen.
