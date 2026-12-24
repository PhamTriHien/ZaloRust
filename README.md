# ZaloRust

Native cross-platform desktop client for Zalo (`chat.zalo.me`) built in pure Rust (`eframe`/`egui` + `wgpu`), communicating directly with Zalo's HTTP/HTTPS endpoints and binary WebSocket servers.

## Performance Comparison

![ZaloRust vs Official Zalo PC Performance Comparison](docs/screenshots/00-performance-comparison.png)

| Metric | Official Zalo PC v26.12.10 *(Electron 43, hidden offline)* | ZaloRust v1.1.8 *(Active, 1,323 chats)* | ZaloRust v1.1.8 *(System Tray Idle)* |
| :--- | :---: | :---: | :---: |
| **Private RAM** (`WorkingSetPrivate`) | 930.6 MB | 222.6 MB *(-76.1%)* | **5.6 MB** *(-99.4% · 166× less)* |
| **Total Working Set** | 1,478.5 MB | 297.7 MB *(-79.9%)* | **11.8 MB** *(-99.2% · 125× less)* |
| **Private Commit** | 1,430.6 MB | 301.3 MB *(-78.9%)* | **249.5 MB** *(-82.6% · 5.7× less)* |
| **Install Size** *(1 version)* | 738.9 MB *(199 files)* | **67.5 MB** *(1 standalone `.exe`, -90.9% · 10.9× smaller)* | **67.5 MB** *(1 file)* |
| **OS Processes** | 9 | **1** *(-88.9% · 9× fewer)* | **1** *(-88.9% · 9× fewer)* |
| **OS Threads** | 302 | 40 *(-86.8% · 7.6× fewer)* | **30** *(-90.1% · 10.1× fewer)* |
| **OS Handles** | 4,982 | 1,310 *(-73.7% · 3.8× fewer)* | **1,245** *(-75.0% · 4× fewer)* |

> *Measured live on Windows 11 Home Single Language (Build 26300), AMD Ryzen 5 7640HS, 15.3 GB RAM. Official Zalo PC v26.12.10 was launched offline with `--hidden` (15s post-launch across all 9 processes; all 3 installed versions on disk total 1,914.9 MB). ZaloRust v1.1.8 was sampled while logged in with a live database.*

## Screenshots

> *Screenshots rendered offscreen with synthetic demo users, avatars, media, and conversations.*

### Authentication

![QR Code Login](docs/screenshots/01-login-qr.png)

### Main Chat (Dark & Light Themes)

![Main Chat - Dark Theme](docs/screenshots/02-chat-main-dark.png)

![Main Chat - Light Theme](docs/screenshots/03-chat-main-light.png)

### End-to-End Encryption, Search & Emoji Picker

| E2EE Chat & Info Drawer | In-Chat Search & Filters |
| :---: | :---: |
| ![E2EE Chat and Info Drawer](docs/screenshots/04-chat-e2ee-drawer.png) | ![In-Chat Search](docs/screenshots/05-in-chat-search.png) |

![Emoji Picker](docs/screenshots/06-emoji-sticker-picker.png)

### Contacts, Groups, To-Do & My Cloud

| Contacts Directory | Groups & Communities |
| :---: | :---: |
| ![Contacts Directory](docs/screenshots/07-contacts-friends.png) | ![Groups Directory](docs/screenshots/08-contacts-groups.png) |

| To-Do Workspace | My Cloud |
| :---: | :---: |
| ![To-Do Workspace](docs/screenshots/09-todo-workspace.png) | ![My Cloud](docs/screenshots/10-cloud-workspace.png) |

### Pure-Rust Native Video Call

![Native Video Call](docs/screenshots/11-native-video-call.png)

### Profile & Productivity Modals

| Account Profile | Create Group |
| :---: | :---: |
| ![Account Profile](docs/screenshots/12-profile-modal.png) | ![Create Group](docs/screenshots/13-create-group.png) |

| Create Poll | Quick Text File Editor |
| :---: | :---: |
| ![Create Poll](docs/screenshots/14-create-poll.png) | ![Quick Text File Editor](docs/screenshots/15-text-file-editor.png) |

### Settings & Sync

| Appearance | Privacy & Security |
| :---: | :---: |
| ![Settings - Appearance](docs/screenshots/16-settings-appearance.png) | ![Settings - Privacy](docs/screenshots/17-settings-privacy.png) |

| Storage & Cache | Keyboard Shortcuts |
| :---: | :---: |
| ![Settings - Storage](docs/screenshots/18-settings-storage.png) | ![Settings - Shortcuts](docs/screenshots/19-settings-shortcuts.png) |

![Settings - Account & Mobile Sync](docs/screenshots/20-settings-account-sync.png)

## Workspace Architecture

The workspace (`edition = "2024"`, `rust-version = "1.95"`) is organized into three crates:

### `crates/zalo-proto`

Pure-Rust implementation of the Zalo Web / Desktop wire protocol, cryptography, and REST/WebSocket APIs:

- **HTTP & Version Discovery**: `ZaloClient` with multi-domain `CookieJar`, `ParamsEncryptor` (`zcid`, `zcid_ext`, `signkey`), AES-CBC payload encryption, and dynamic `chat.zalo.me` `zpw_ver` / `zpw_type` bundle detection with active-session and cached bundle fallback (`version.rs`).
- **Authentication**: QR login supporting both Desktop mode (`zpw_type = 24`, default with full features including PC2MB backup) and optional Web mode (`zpw_type = 30`, runs alongside Official Zalo PC without session kickout), saved-session restoration, and password/OTP/captcha/security-question login flows (`auth.rs`).
- **Real-Time WebSocket**: AES-GCM + zlib frame decoding and automatic reconnect/endpoint rotation handling messages, typing, reactions, delivered/seen receipts, recalls, group/friend events, and upload `file_done` callbacks (`ws.rs`).
- **End-to-End Encryption (`signal.rs`, `api/e2ee.rs`)**:
  - 1-1 Signal E2EE using X3DH and Double Ratchet (`PreKeyWhisperMessage`, `WhisperMessage`) plus linear/block-CTR media encryption.
  - Group E2EE using Signal Sender Keys (scoped per device), XEdDSA signatures, and AES-256-CBC payload encryption (`SenderKeyDistributionMessage`, `SenderKeyMessage`).
- **ZCloud & Transfers (`api/zcloud.rs`, `api/transfer.rs`)**: ZCloud/ZFamily `98yS` envelope crypto, RSA-2048 OAEP key wrapping, chunked cloud/backup upload & download APIs, and PC2MB transfer helpers.
- **Domain APIs & Pure-Rust VoIP Transport (`api/`, `zrtc.rs`, `rtp.rs`, `srtp.rs`)**: `messaging`, `conversations`, `friends`, `groups`, `catalog`, `stickers`, `voip` (`/api/voicecall/*` signaling & call control), pure-Rust `zrtc` relay/P2P media transport, RTP/RTCP framing, and RFC 3711 SRTP (`AES-CM-HMAC-SHA1`) media encryption.

### `crates/zalo-store`

Local storage, encryption vaults, and media cache layer:

- **SQLite Persistence (`db.rs`)**: Thread-safe SQLite WAL database (`schema v11`) storing users, groups, conversations, messages, reactions, drafts, quick messages, boards, scheduled messages, sticker cache, and ZCloud items.
- **Search**: Full-text message and history search powered by SQLite FTS5 (`messages_fts`) with Vietnamese diacritic folding (`fold_vietnamese`) and substring fallback.
- **Multi-Account & Security (`session.rs`, `paths.rs`)**: Per-account isolated profile/database/cache directories (`AccountStore`), DPAPI-protected vaults on Windows (`SessionVault`, `AppLockVault`, `PCloudKeyVault`), and local PBKDF2-HMAC-SHA256 app-lock passcode hashing.
- **Backup & Export**: Encrypted `.zbak` backup export/restore (`ZBAK1\0` header, PBKDF2 + AES-256-GCM), PC2MB transfer compatibility, and redaction of E2EE private keys/session secrets on plain JSON export.

### `crates/zalo-app`

Native desktop client (`ZaloRust`) built with `eframe` / `egui 0.37` and `wgpu`:

- **Cross-Platform Graphics & OS Integration**: DX12 / Vulkan / DWM Glass, WinRT desktop features, and ownership-safe `zalo://` URI backup/restore on Windows, Metal on macOS, Vulkan / GL on Linux, and cross-platform clipboard support.
- **Messaging & E2EE (`e2ee_service.rs`, `runtime.rs`)**: Live WebSocket reconnect/recovery, 1-1 and Group E2EE session management, replies, reactions, recall/delete, forwarding, rich text/mentions, stickers, polls, and attachments.
- **ZCloud (`zcloud_service.rs`)**: Personal Cloud sync, RSA key setup/unlock, ZFamily usage views, conversation/item pinning, and backup workflows.
- **Pure-Rust Native VoIP (`native_voip.rs`, `ui/call_view.rs`, `audio.rs`)**: Built-in 1-1 and group voice/video calling with zero external binaries (`ZaloCall.exe` / Official Zalo PC not required) — featuring `rusty-opus` audio encode/decode, `rodio` live playback, Windows Media Foundation H.264 MFT video encode/decode, and a native in-app call overlay (expanded stage and minimized pill).

## Releases & Verification

Prebuilt artifacts for **Windows (`x86_64`, `aarch64`)**, **macOS (`arm64`, `x86_64`)**, and **Linux (`x86_64` `.deb` & `.tar.gz`)** are built cleanly from source in GitHub Actions with `SHA256SUMS.txt` and GitHub SLSA Build Provenance Attestations:

```bash
gh attestation verify ZaloRust-v1.0.0-windows-x86_64-setup.exe -R PhamTriHien/ZaloRust
```

### SmartScreen / Gatekeeper & Code Signing Note

- Releases are built transparently via GitHub Actions with zero packers (`UPX`, etc.), full PE version metadata, `asInvoker` execution manifest, and SLSA build provenance to minimize antivirus false positives.
- Until a trusted Authenticode / Apple Developer ID signing certificate is configured in repository secrets, first-time installs of unsigned community builds may still trigger Windows SmartScreen or macOS Gatekeeper prompts.
- Optional repository secrets to enable automatic signing in `.github/workflows/release.yml`:
  - **Windows**: `WINDOWS_SIGNING_CERT_BASE64`, `WINDOWS_SIGNING_CERT_PASSWORD`
  - **macOS**: `APPLE_SIGNING_CERT_BASE64`, `APPLE_SIGNING_CERT_PASSWORD`, `APPLE_SIGNING_IDENTITY`, and optionally `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD` for notarization.

## Build & Test

```powershell
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
```

## Excluded / External Scopes

- **External VoIP Binaries**: Zero proprietary binaries are bundled or required; voice and video calls run 100% natively in pure Rust (`zrtc`, RFC 3711 SRTP, `rusty-opus`, Windows Media Foundation H.264 MFT, and native call UI) with zero dependency on Official Zalo PC or `ZaloCall.exe` (`ZaviMeet.exe` remains excluded).
- **LAN Peer Discovery**: `/api/lan/*` endpoints are omitted because LAN peer discovery is disabled upstream by Zalo (`isOffLanFriends: true`).
- **Close Friends ("Bạn thân")**: Interactive close-friend toggles are omitted because the feature is disabled upstream by Zalo (`isOffCloseFriendFeature: true`); use conversation labels ("Phân loại") instead.
