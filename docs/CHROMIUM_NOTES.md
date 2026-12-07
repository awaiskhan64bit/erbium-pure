# Chromium / WebView2 architecture notes

Date: 2026-12-07
Purpose: architecture study only. What a browser engine has to do, observed from a shipped Chromium-based binary. No Chromium source was cloned, no code was extracted or ported, no binary was modified. Notes are interoperability observations and general engine design, not a port plan.

## 1. Target and method

| Item | Value |
| --- | --- |
| Target | `C:\Program Files (x86)\Microsoft\EdgeWebView\Application\158.0.4370.61\msedgewebview2.exe` |
| Product version | Edge WebView2 158.0.4370.61 |
| Size / hash | 4,775,752 bytes, sha256 `d59fa85f4b244c71d4349203e72a78a923162dd2d503df66bdab93412035f786` |
| Format | PE32+ (x86_64), SegmentHeap manifest, `asInvoker`, Common-Controls v6 |

Tooling (REA over Code Mode):

- `inspect_pe_resources` on the exe: PE header facts, 65 resources, version/resource tree.
- `open_binary` + Ghidra 12.1.4 on `webview2_integration.dll` (31 KB): imports, exports, strings. The exe itself (4.7 MB) exceeded Ghidra's fixed 330 s startup budget, so it could not be fully analyzed in this session. That is a tooling limit, not a property of the binary.
- `inspect_binary_layout` and `execute_rizin_command` are unavailable for PE on this host (Linux-only / Windows-native blocked), so PE layout came from the resource inspector.
- String-level subsystem map: chunked read of `msedge.dll` (385 MB) and `msedge_renderer.dll` (243 MB), collecting only embedded source-path strings and grouping their prefixes. This is metadata, not code.

## 2. What the binary tells us

### Process model

The browser is split into OS processes, each launched as a variant of the same executable, selected by switches found in the binary:

- `--type=gpu-process`
- `--type=renderer` with `--renderer-sub-type=`
- `--type=utility` with `--utility-sub-type=`:
  - `network.mojom.NetworkService`
  - `audio.mojom.AudioService`
  - `storage.mojom.StorageService`
- `--service-sandbox-type=mf_cdm` (media foundation CDM, protected content)

Thread names embedded in the binary mirror the process split: `CrBrowserMain`, `CrRendererMain`, `CrGpuMain`, `VizCompositor`, `Compositor`, `BrowserIO`, `NetworkService`, and per-process `ForegroundWorker` / `BackgroundWorker` pools (`GPU.*`, `Renderer.*`, `Browser.*`).

Helper executables shipped beside it: `msedge_proxy.exe`, `elevation_service.exe`, `notification_helper.exe`, `identity_helper.exe`, `platform_experiences_helper.exe`, `cookie_exporter.exe`, plus a Crashpad handler.

### IPC

Inter-process communication is Mojo:

- `mojo/message_pipe`, `mojo/invitation`, `mojo/data_pipe_consumer`, `mojo/data_pipe_producer`, `mojo/shared_buffer`, `mojo/platform_handle`, `mojo/watcher`
- `MojoHandleTable`, `MojoLevelDB`
- interface names such as `network.mojom.NetworkService`, `audio.mojom.AudioService`, `storage.mojom.StorageService`, `media.mojom.MediaFoundationServiceBroker`
- tracing categories `toplevel.ipc`, `toplevel.flow`, `mojom.flow`

The lesson: the engine's own subsystems talk through typed message pipes and shared memory, not direct calls, so any subsystem can later move to another process.

### Sandbox (Windows)

Observed strings and source references:

- AppContainer: `CreateAppContainerProfile`, `DeriveAppContainerSidFromAppContainerName`, `DeriveRestrictedAppContainerSidFromAppContainerSidAndRestrictedName`, `CreateAppContainerToken`, capability SIDs, profile directory locking.
- Job objects: `CreateJobObjectW`, `AssignProcessToJobObject`, `SetInformationJobObject`, `QueryInformationJobObject`, `TerminateJobObject`.
- Mitigations: `SetProcessMitigationPolicy`, `GetProcessMitigationPolicy`, `g_shared_startup_mitigations`, `g_shared_delayed_mitigations`, `desiredMitigations`, `platformMitigations`, `Lockdown`, `lockdownLevel`.
- Less privileged network sandbox profile names: `lpacEdgeNetworkSandbox`, `lpacChromeNetworkSandbox`, and channel variants.
- `IsSandboxedProcess`, `Chrome Sandbox`.
- Source files referenced: `sandbox\win\src\app_container_base.cc`, `broker_services.cc`, `heap_helper.cc`, `process_mitigations.cc`, `sandbox_policy_base.cc`, `startup_information_helper.cc`.

So the Windows sandbox is: a broker in the browser process, a restricted token plus AppContainer for each child, a job object for lifetime and limits, and a stack of process mitigations applied at startup and again after lockdown.

### GPU and compositor

GPU-side object and memory model (from string names):

- `gpu::SharedImageStub`, `SharedImageManager`, `gpu::BufferManager`, `gpu::RenderbufferManager`, `gpu::TextureManager`, `gpu::ServiceDiscardableManager`, `gpu::ServiceTransferCache`
- memory dump paths: `gpu/shared_images`, `gpu/transfer_cache`, `gpu/command_buffer_memory`, `gpu/discardable_cache`, `gpu/shader_cache/graphite_cache`, `gpu/vulkan/vma_allocator`, `gpu/viz_buffer_queue`
- rasterizers/backends: Skia with Graphite, ANGLE, Dawn, Vulkan; trace categories `gpu.angle`, `gpu.dawn`, `disabled-by-default-gpu.service`, `disabled-by-default-vulkan.vma`
- GPU libs in the folder: `vk_swiftshader.dll`, `vulkan-1.dll`, `d3dcompiler_47.dll`, `dxcompiler.dll`

The compositor runs on its own thread in its own process: `VizCompositor`, `components\viz\service`, `viz_compositor_thread_runner_impl`, trace category `disabled-by-default-display.framedisplayed` (a frame was displayed). Rendering produces frames that are submitted to the browser-side compositor and presented to the window system.

### Renderer

- Separate binary `msedge_renderer.dll` (243 MB), 737 source prefixes under `content\`, Blink under `third_party\blink\renderer` (1041), V8 (56).
- Thread `CrRendererMain` plus renderer worker pools.
- This is where HTML, CSS, layout, paint, JS and the DOM live.

### Networking

- `NetworkService` runs in a utility process, sandboxed separately (LPAC network profile).
- Sources: `services\network`, `net\dns`, `net\http`, `net\socket`, `net\cert`, `net\quic`, `net\spdy`, `net\websockets`, `net\ssl`, `net\disk_cache`, `net\proxy_resolution`, `net\url_request`, `net\cookies`, plus `net\third_party\quiche` (QUIC) and BoringSSL.
- The browser exe imports `WINHTTP.DLL` for OS HTTP on the browser side, and `services\cert_verifier` exists as its own service.

### Storage

LevelDB and SQLite are both present: `IndexedDB`, `LocalStorage`, `SessionStorageSqlite`, `disk_cache`, history LevelDB paths (`history/delta_file_service/leveldb_*`). Storage is served by `storage.mojom.StorageService`.

### Crash, tracing, metrics

Crashpad (with an Edge Watson uploader), Perfetto tracing, `base\threading\hang_watcher.cc` (thread hang detection), stack sampling profiler, process memory dumps. The browser exe imports `DBGHELP.DLL`, `WER.DLL`.

### UI shell

`ui\views\controls` (native widget toolkit), DPI awareness handling (`WebView2_SetDpiAwareness`, `SetProcessDpiAwarenessContext`), named pipes for WCOS integration. `webview2_integration.dll` exports the host-compositor bridge: `OpenSharedResource`, `PrepareVisualForWcos`, `VisualFromHwnd`, `RegisterUIAEndpointBrowser`, `ConnectUiaHostProviderFromEndpoint`. WebView2 draws into a visual tree owned by the host app, so the compositor must be able to share a visual with another process.

### Browser EXE imports

`MSEDGE_ELF.DLL` (Chromium's early-loading bootstrap, sandbox and hook setup), `KERNEL32`, `NTDLL`, `ADVAPI32`, `DBGHELP`, `SHELL32`, `WER`, `USER32`, `OLE32`, `WINMM` (audio), `USERENV`, `SHLWAPI`, `VERSION`, `WINHTTP`, `api-ms-win-core-winrt*`, `api-ms-win-shcore-scaling` (DPI), `api-ms-win-power-base` (power management).

## 3. What we can and cannot learn from this binary

Can learn:

- How the engine is partitioned into processes and services, and what each one owns.
- The IPC shape (typed interfaces, message pipes, shared memory, handles).
- The Windows sandbox strategy (AppContainer, job object, mitigations, lockdown).
- The GPU resource model (shared images, transfer cache, command buffers, compositor frame submission).
- The full subsystem inventory: HTML/CSS/layout/paint/JS in the renderer, network service, storage service, audio service, media/CDM, PDF, extensions, accessibility, crash and tracing.

Cannot learn:

- Actual algorithms: layout rules, paint ordering, JS semantics, network stack details. Those are code, and we did not read or copy code.
- Which source file runs in which process. A linked string only proves the code is in that binary, not that it executes in that process. The `net\` and `gpu\` prefixes in `msedge_renderer.dll` are shared-library code, not proof of a network service in the renderer.
- Anything about performance numbers or memory budgets from static inspection.

## 4. Subsystem map

| Subsystem | Chromium pieces observed | Job of a browser engine |
| --- | --- | --- |
| Browser process | `chrome\browser`, `content\browser`, `CrBrowserMain` | Own the UI, tabs, profiles, policy, orchestration |
| Renderer | `msedge_renderer.dll`, Blink, V8, `content\renderer` | Parse HTML/CSS, build DOM, layout, paint, run JS |
| GPU process | `--type=gpu-process`, `gpu\command_buffer`, SharedImage, ANGLE/Dawn/Skia Graphite | Rasterize and composite, own the GPU context |
| Viz / compositor | `components\viz\service`, `VizCompositor`, `CompositorFrame` | Build frames, schedule display, submit to the OS |
| Network service | `services\network`, `NetworkService`, QUIC, BoringSSL, disk cache | Fetch, resolve, connect, TLS, cache, cookies |
| Storage service | `storage.mojom.StorageService`, LevelDB, SQLite | Persist local/session storage, IndexedDB, cache |
| Audio service | `audio.mojom.AudioService`, WINMM | Decode and play audio out of process |
| Sandbox broker | `sandbox\win\src`, AppContainer, job objects, mitigations | Confine every child process |
| Mojo / IPC | `mojo\*`, `ipc\*` | Typed cross-process messaging and shared memory |
| Crash / tracing | Crashpad, Perfetto, hang watcher | Observe and recover from failures |
| UI toolkit | `ui\views`, DPI handling, host visual bridge | Widgets, windows, input, high-DPI, composition interop |

## 5. What our Rust engine must do itself

Derived from the above, mapped to the module ownership in `OWNERSHIP.md`. This is a scope list, not a priority order.

### Rendering pipeline (the core, all ours)

- [ ] HTML parsing into a DOM, tolerant of malformed input, incremental where possible (`src/dom.rs`)
- [ ] CSS parsing, selector matching, cascade, computed values, inheritance (`src/css.rs`)
- [ ] Box tree construction, block and inline layout, line wrapping, margins/padding/borders (`src/layout.rs`)
- [ ] Display list, painting order, stacking contexts, clipping, glyph rasterization (`src/paint.rs`)
- [ ] Layer/tile model and a compositor loop: dirty regions, frame scheduling, vsync (new, no module yet)
- [ ] Damage tracking and partial repaint, so scrolling and animation do not repaint the world

### JavaScript

- [ ] Embeddable JS engine (Boa) with a DOM binding layer (`src/js.rs`)
- [ ] Event loop, timers, microtask queue, event dispatch to DOM listeners
- [ ] Separate the JS heap from layout/paint state so a script error cannot corrupt rendering

### Networking and storage

- [ ] HTTP/1.1 and HTTP/2 client with TLS, redirects, chunked bodies, compression, timeouts, size caps (`src/net.rs`)
- [ ] DNS, connection reuse, proxy handling, cookies
- [ ] HTTP cache on disk, then local/session storage; a real database only when needed
- [ ] Origin model and request context, not just a URL fetcher

### Process and security architecture

- [ ] Keep one process now, but draw the IPC boundary early: renderer-side state vs browser-side state, message types, shared buffers
- [ ] Same-origin policy, CORS, CSP, mixed content, permission prompts
- [ ] Sandbox is a later phase; when it comes, Windows means AppContainer, job objects and process mitigations (we saw all three)
- [ ] Crash isolation, a crash reporter, and a hang detector
- [ ] Tracing from day one (a frame time breakdown is the only way to keep the engine fast)

### Platform shell

- [ ] Window creation, input, scrolling, hit testing, IME, DPI awareness (`src/window.rs`)
- [ ] Native chrome: address bar, buttons, menu (`src/chrome.rs`)
- [ ] Tabs, per-tab state, session restore (`src/tabs.rs`)
- [ ] Accessibility tree (not started, and required for a real browser)
- [ ] Media playback and audio out (not started)
- [ ] PDF viewing (not started, optional)

### GPU

- [ ] Start with software rasterization; keep the paint output in a form a GPU uploader can consume later
- [ ] When the GPU path arrives: one GPU owner, shared textures between processes, a transfer cache, and a compositor that can hand a frame to the OS compositor (WebView2's `OpenSharedResource` / `PrepareVisualForWcos` show the host-shared-visual pattern)

## 6. Constraints respected

- No Chromium checkout, no WebView in the product, no binary modification, no licensing bypass.
- The binary was read statically only; nothing was executed or patched.
- All notes above are behavioral/architectural observations, not copied code.
