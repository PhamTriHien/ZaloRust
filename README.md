# ZaloRust

Native cross-platform desktop client for Zalo (`chat.zalo.me`) built in pure Rust (`eframe`/`egui` + `wgpu`), communicating directly with Zalo's HTTP/HTTPS endpoints and binary WebSocket servers.

## Screenshots

> *User avatars, contact names, custom labels, and message contents are blurred for privacy.*

### Main Chat

![Main Chat](docs/screenshots/01-chat-main.png)

### Conversation Info & In-Chat Search

| Conversation Info Drawer | In-Chat Search & Filters |
| :---: | :---: |
| ![Conversation Info Drawer](docs/screenshots/02-chat-info-drawer.png) | ![In-Chat Search & Filters](docs/screenshots/03-in-chat-search.png) |

### Contacts, To-Do & Cloud

| Contacts & Groups | To-Do (Tasks) |
| :---: | :---: |
| ![Contacts & Groups](docs/screenshots/04-contacts.png) | ![To-Do](docs/screenshots/05-todo.png) |

![My Cloud](docs/screenshots/06-cloud.png)

### Modals & Tools

| Create Group | Quick Text File Editor |
| :---: | :---: |
| ![Create Group](docs/screenshots/07-create-group.png) | ![Quick Text File Editor](docs/screenshots/08-text-editor.png) |

### Settings & Keyboard Shortcuts

| General Settings | Keyboard Shortcuts |
| :---: | :---: |
| ![General Settings](docs/screenshots/09-settings.png) | ![Keyboard Shortcuts](docs/screenshots/10-settings-shortcuts.png) |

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
