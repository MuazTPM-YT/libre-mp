# Epson iProjection 4.10 — Reverse-Engineering Evidence

Static analysis only. The installer and its programs were never run.
Tools: REA 6.8.0 (`rea-agents`) with Ghidra 12.1.2, 7-Zip, GNU strings.

Each finding is marked:

- **Observed** — read directly from the binary or the decompiled code.
- **Inferred** — a conclusion from observed facts. Not proven.
- **Unknown** — not answered yet.

## 1. What the installer holds

| Item | Value |
|---|---|
| Installer | `iProV410Win_Web.exe`, SHA-256 `0fc884cbdeb16e63704bcc60393496ff6401a24a277bcce6d7178e185ce47244` |
| Signer / version | SEIKO EPSON CORPORATION, "Epson iProjection Ver.4.10", 4.1.0.0 |
| Layout | PE stub → CAB resource (`.rsrc/1041/5428/131`) → `InstDataX64/Epson iProjection Ver.4.10.msi` (also ARM64, x86, and an old InstallShield copy) |

Programs that matter (from the x64 MSI, names from each file's version resource):

| File | Role (observed from class names and strings) |
|---|---|
| `EMP_PJCON.dll` (SHA-256 `4c70d248…4581`) | **The protocol.** All EEMP and EPRD code, connect, keep-alive, capabilities, picture encoders, AES, multi-PC, moderator, WebRTC glue. |
| `EMP_NMANG.dll` (SHA-256 `c18694f8…29ab`) | Network manager: projector search (`CEconSearchTcpThread`), "show keyword on projector" (`CEconDisplayKeywordTcpThread`), Wi-Fi join (`CWirelessLANVista`), capability logging. |
| `EMP_ENGN.dll`, `EMP_MPPCore.dll`, `EMP_MPP.exe` | Engine, app core, user interface. |
| `WebRTCManager.dll` | WebRTC transport (newer projectors). |
| `EMP_VHID*.sys`, `EMP_IPAU.sys`, `EMP_NSAU.sys` | Virtual HID (remote mouse/pen) and virtual audio drivers. |

`EMP_PJCON.dll` decompiled in full: 11 695 functions written, 746 external or bodiless
(REA journal, target SHA-256 `4c70d248…4581`, analysis profile `bf9186f7…a7`).

## 2. Findings that confirm LibreMP

1. **EEMP header** — Observed. `FUN_18021c410` accepts a message only when bytes 0–3 are `EEMP`
   and bytes 4–5 are `01`. Builders write `EEMP` `0100`, the sender IPv4 (only when the socket
   family is IPv4), the command (u32 LE), then the payload length (u32 LE). Same as
   `core/src/protocol.rs::eemp_header`.
2. **Capability `0x0015` is the source of LibreMP's magic numbers** — Observed in the RESEARCHLAB
   capture, decoded with the type/length layout seen in the code:
   - Type 3 = `00 04 00 03` → 1024×768 (u16 LE). LibreMP sends this frame size (`ProjectorCaps::frame_size`).
   - Type 5 = list of picture encodings, 22 bytes each: encoding, sub-encoding, align, rect unit,
     rect min, **rect max**, throughput. Encoding `07/0b`: unit 8×8, min 16×16,
     **max 624×416**. This is LibreMP's `MAX_TILE_W`/`MAX_TILE_H`. Encodings `07/09`, `07/0d`
     and `00/00` allow up to 656×416.
3. **Login reply refusal byte, goodbye `0x0104`/`0x0105`, registration `0x0002`** — consistent
   with the code paths named `SendEconDisconnect`, `SendEconConnectCommand`. No contradiction found.

## 3. Findings that are new

1. **The connect (login) body carries the stream size and pixel format** — Observed.
   `CEasyCommand::MakeReqConnect` (`FUN_18021c210`) fills, at payload offsets:

   | Payload offset | Size | Meaning | RESEARCHLAB value |
   |---|---|---|---|
   | 4 | 1 | connect type (0, 2 or 3 by flags) | `00` |
   | 5 | 8 | 8 bytes from the caller | `38 0f 00 00 00 00 00 00` |
   | 22 | 1 | a timeout in ms ÷ 1000 | `0f` (15 s) |
   | 24 | 2+2 | **client resolution**, u16 LE | 1024, 768 |
   | 28 | 13 | **pixel format**, RFB style: bpp 32, depth 32, big-endian 0, true colour 1, max 255/255/255, shifts | `20 20 00 01 ff 00 ff 00 ff 00 00 08 10` |
   | 44 | 2 | two flag bytes | `01 0e` |

   A 16-bit format is also built (`bpp 16`, max 31/63/31, shifts 11/5/0).
   LibreMP sends these bytes as a fixed copy. **Inferred:** a projector that reports a larger
   panel can be asked for a larger stream here. The old 1280×800 test failed. Unknown: whether
   it failed because the capability did not allow it, or because another field disagreed.
2. **Projector function flags (capability type 8)** — Observed bit layout from the logger
   `FUN_180202d00`. RESEARCHLAB sends `9f 03 f0 d5 00 00 00 00`:

   | Byte.bit | Flag | RESEARCHLAB |
   |---|---|---|
   | 0.0 | InterruptConnection | 1 |
   | 0.2 | PauseAndResume | 1 |
   | 0.3 | RetryConnection | 1 |
   | 0.5 | RectWithoutHeader | 0 |
   | 0.7 | UniDirectionalTCPConnect | 1 |
   | 1.0 | DES | 1 |
   | 1.1 | AES | 1 |
   | 1.2 | AES-EP-CTR | 0 |
   | 2.0 | StretchJPEG | 0 |
   | 2.3 | WhiteboardSharing | 1 |
   | 2.4 | WebRemote | 1 |
   | 2.6 | DisplayKeyword | 1 |
   | 2.7 | ConnectionIdentifier | 1 |
   | 8.0 | BiDirectionalTCPKeepAlive | not sent (record is 8 bytes) |
   | 8.6 | QRConnect | not sent |

3. **Encryption is optional** — Observed. `CProjector::GetEncryptType` returns 0 (none) unless the
   user turned encryption on. When on, it picks AES-EP-CTR (3), AES (1) or DES (2) from the flags
   above. The RESEARCHLAB capture is plain text, so encryption was off there. Classes:
   `CEncoderAES_Win`, `CEncoderAESEPCTR_Win`, BCrypt key-pair + symmetric APIs, and an embedded
   `-----BEGIN PUBLIC KEY-----`. Unknown: the key exchange.
4. **EEMP keep-alive, command `0x000A`** — Observed. `CKeepAlive::Exec` (`FUN_1802456e0`) sends a
   bare 20-byte `EEMP0100` header with command 10 and length 0, and times out the session when the
   projector's keep-alive stops. **Inferred:** used with `BiDirectionalTCPKeepAlive`, which
   RESEARCHLAB does not report. LibreMP does not send it.
5. **New capability list format** — Observed in `FUN_18021bc80`: u32 total length, then records of
   u32 LE type + u32 LE size + data, ended by type `0xFFFFFFFF`. Known types: 4–8, 0x0E–0x13,
   0x1B, 0x1E, 0x21, 0x25, 0x26, 0x28, 0x29. RESEARCHLAB uses the older form: u8 type + u8 length.
   **Inferred:** newer projectors (the `NSC10` classes) use the u32 form. LibreMP parses neither.
6. **Picture encodings** — Observed classes: JPEG, LZO, ZLIB, RAW16, RAW32, RAWEX16, RAWEX, EIC.
   LibreMP sends JPEG only, which RESEARCHLAB accepts.
7. **Features LibreMP lacks** — Observed method names in `EMP_PJCON.dll`: multi-PC split screen
   and layout (`NextMalutiLayoutCmd`), moderator (`RequestModeration`), screen delivery to other
   PCs, user lists, PC-to-PC messages (`U2UCommand`), audio (`SendPconAudioData`, real audio, not
   silence), movie mode (`SendReqMovie`), pen/mouse forwarding (`SendStartFwdPenData`, HID
   drivers), ESC/VP.net projector control (`SendESCVPCommand`), projector logs, WebRTC
   (`SendWebRTCOfferSDP`), dynamic resolution change (`SendUpdateClientResolution`), TCP search
   and "display keyword" request (`EMP_NMANG.dll`).

## 3b. Two connect paths: old "NSC" and new "NSC10" (added 2026-11-16)

Found while checking why the lab projector EBC0E9E5 fails. Ghidra 12.2 headless, same `EMP_PJCON.dll`
(SHA-256 `4c70d248…4581`). REA 6.8.0 refused Ghidra 12.2, so Ghidra ran directly.

1. **Two client stacks** — Observed. `CProjectorManagerNSC` + `CEconProjectionClientNSC` (manager type 0) and
   `CProjectorManagerNSC10` + `CEconProjectionClientNSC10` (type 3). The factory is `FUN_180271f70`. The type comes
   from the caller (`FUN_18026a9f0`, connect info offset 4), so the choice is made outside `EMP_PJCON.dll`.
   Unknown: which projector field selects it.
2. **The PC listens on TCP 3620** — Observed. Both managers call `CreateEconServer` (vtable `+0x1b0`) before they
   connect. `CEconProjectionServer::Setup` (`FUN_18023ac70`) sets port `0xe24` (3620).
   `CEconProjectionServerNSC::Run` (`FUN_18023b1c0`) opens a TCP socket, sets `SO_REUSEADDR`, binds, listens
   (backlog 4), and accepts. It keeps the accepted socket as the control ("Econ") socket of the client whose
   projector address matches the caller.
3. **The old path sends the connect request by UDP** — Observed. `CEconProjectionClientNSC::SendEconConnectCommand`
   (`FUN_18022d9c0`) sends over the open TCP link only when projector-info field `0x698` is 1. Otherwise it calls
   `CEconProjectionClientNetwork::SendUDP` (`FUN_18022a030`): a datagram to the projector's port 3620
   (`SO_BROADCAST` + `SO_REUSEADDR` set). The projector then calls the PC back on TCP 3620.
   The NSC10 client always connects by TCP first (`FUN_18023a240`).
4. **Flag `UniDirectionalTCPConnect` (byte 0, bit 7)** — Observed in the logger. **Inferred:** a projector without
   it uses the call-back. RESEARCHLAB has it (`0x9f`). In the RESEARCHLAB capture, every TCP link goes from the PC.
5. **The search reply (`0x0003`) is read by `EMP_NMANG.dll`** — Observed. `CEconClient::AnalysisEconSearchData`
   (`FUN_180012b70`) and `FUN_1800133d0` copy payload bytes 36–43 into projector-list fields.
   RESEARCHLAB: `01 00 0b 00 00 01 00 00`. Unknown: their meaning.

6. **Who picks the path** — Observed. `EMP_ENGN.dll` (SHA-256 `2ebb9a60…0a6c`) loads `EMP_PJCON.dll` with
   `LoadLibraryW` + `GetInstanceEP` (`FUN_180003f20`). `CEngine` connect (`FUN_180004700`) passes connect-info
   offset `0x8c` to PJCON vtable `+0x130`, adds each projector (`+0x30`), then connects (`+0x50`).
   The exported `iProUtils_StartConnect` (`0x180006b20`) always sets offset `0x8c` to 3 (NSC10).
   `EMP_MPPCore.dll` (`CMgrNetwork::RunConnect`, `0x1800236c0`) also loads PJCON. Unknown: the value it passes.
   These two files were decompiled with REA 6.8.0 + Ghidra 12.1.4. Hopper 5.19 gave the same result for
   `CEconProjectionServer::Setup` (port `0xe24`).

7. **iProjection 4.10 always uses NSC10** — Observed, checked instruction by instruction (objdump), not only in
   decompiled code. The chain:
   - `EMP_MPPCore.dll` (SHA-256 `4b72721a…f8d3`) `CMgrNetwork::Initialize` (`0x180025fc0`): writes size `0x24f8` at
     `[rbp-0x30]` (`0x1800260f4`) and **3** at `[rbp-0x2c]`, struct offset 4 (`0x18002619b`, logged as
     `nApplicationKind:3`). No branch skips it; the only other exit is a `GetModuleFileNameW` failure, which returns
     without starting the engine. At `0x180026537` it passes `&[rbp-0x30]` to `[[rdi+0x7b8]]+0x10`.
   - `[rdi+0x7b8]` is the second word of the holder at `+0x7b0` (`0x1800219d0` line `pCVar3 = param_1 + 0x7b0`),
     filled by `FUN_180020fe0`: `LoadLibraryW("EMP_ENGN.dll")` + `GetInstanceEP` → `CEngine` (`0x180265828`).
   - `CEngine` vtable `0x180221068` (found from RTTI bytes) slot `0x10` = `0x180003950`
     (`CNetworkManager::Initialize`). It copies the caller's offset 4 into a new init struct (`0x180003cc2`:
     `mov eax,[rbx+4]`) and calls the PJCON instance at `[rdi+0x18]` slot `0x10` (`0x180003db9`).
   - PJCON's `GetInstanceEP` returns `0x1803f6920`. Its constructor (`0x1800019a0`) stores vtable `0x180394148` there
     (the `CProjectionControllerWin` interface at object offset `0xe8`). Slot `0x10` = `FUN_1802b65c0`, which ends by
     calling `FUN_18026a9f0` with the same struct (`0x1802b67de`). That stores offset 4 at `+0x21c0` and calls the
     manager factory with it (`0x18026aa82`: `mov edx,[rbp+4]`; call `0x180271f70`). Type 3 →
     `CProjectorManagerNSC10`; type 0 → `CProjectorManagerNSC`; anything else → none.
   - At connect time `CMgrNetwork::RunConnect` (`0x1800236c0`) stores −1 at connect-info offset `0x8c`
     (`0x180023eb1`). `CEngine` slot `0xf0` (`0x180004700`) reads it (`0x18000474d`) and calls PJCON slot `0x130`
     = `FUN_18026a530`, which returns at once when the value is −1 (`0x18026a530`: `cmp edx,-1; je`).
   - The other engine entry, `iProUtils_StartConnect` (`0x180006b20`), also uses 3.

   **So the NSC path (UDP request, projector call-back) is never used by iProjection 4.10.** The NSC10 client
   always sends the connect command over its own TCP link (`FUN_180238890`, `SendTCP()`), the same way LibreMP does.
   The PC's TCP 3620 listener still exists in NSC10 (`CEconProjectionServerNSC10::Run`).
8. **Search** — Observed. `EMP_NMANG.dll` `CEconSearchManager::SearchEx` (`FUN_1800207d0`) can search by UDP broadcast,
   UDP unicast and TCP unicast. The RESEARCHLAB capture shows only TCP to `192.168.88.1:3620`, no UDP on 3620.
   - The search command is built by `FUN_18000fad0` (`CEasyCommand`): `EEMP0100`, sender IPv4, command
     `(broadcast ? 1 : 2)`. So a **UDP broadcast search uses command `0x0001`**, unicast uses `0x0002` (the one in
     the capture). `FUN_180012160` sends it to `255.255.255.255` (`0xffffffff`).
   - `FUN_180013cf0` sends it from a UDP socket (`socket(AF_INET, SOCK_DGRAM)`, `SO_BROADCAST`) to the port in
     search-manager field `0x564`, which the constructor sets to `0xe24` (3620) at `0x180029d0b`.
   - Replies are read by `CEconClient::AnalysisEconSearchData` (`FUN_180012b70`): command 3 = projector info,
     command `0x11` = a status update; its own echoed command 1 or 10 is ignored.
   - The fixed search list (`CreateFixedSearchIPList`, `FUN_1800211f0`) holds only known projectors' addresses
     or names resolved by DNS; there is no built-in address list.
   - **The UDP search packet is a bare 20-byte header, length 0.** `CEasyCommand`'s constructor sets its
     header-only flag (`[obj+0x4c] = 1`, `0x18000fb5e`). `GetCreateCmdData` inside `FUN_180012160` tests it
     (`0x18001230f`, `0x1800124af`), allocates 0x14 bytes, writes length `r14d` = 0 (`0x18001262e`) and skips the body
     copy (`0x180012632`). The 48-byte body in the RESEARCHLAB capture belongs to the TCP search, which LibreMP
     already sends byte for byte.
   - The sending socket sets `SO_BROADCAST` and `SO_REUSEADDR`, binds the local NIC address, sends and closes
     (`FUN_180013cf0`). Answers are read by `CEconServer::Run` (`FUN_1800269f0`) on a UDP socket bound to the port in
     field `0x1288`, set to `0xe24` (3620) at `0x180029d9c`.
   - LibreMP does the same since this change (`protocol::udp_search`): from UDP 3620, to `255.255.255.255` and each
     subnet broadcast, used when the usual addresses do not answer and for the "Projectors Nearby" list.

**Correction (2026-11-16):** an earlier note here said EBC0E9E5 likely fails because it needs the old call-back path.
Items 6–7 show iProjection 4.10 never takes that path, so that is unlikely. The cause is still unknown; the first log
from that projector should show it.

LibreMP takes only the NSC10 path. While casting, it listens on TCP and UDP 3620 and logs any call-back
(`protocol::CallbackCatcher`). It does not answer one yet.

## 3c. Why EBC0E9E5 refused LibreMP (solved 2026-11-20)

Field log `logs/libremp-20261120T035638Z-app-3787.log`: Wi-Fi, search and capabilities all worked. The projector
answered the login with **`0x0103`**, payload `00000000 04000000 08000000`, and closed the link 6 s later.
Decompiled with REA 6.8.0 + Ghidra 12.1.4 (`EMP_PJCON.dll`, `EMP_NMANG.dll`), checked in assembly where noted.

1. **`0x0103` = `e_cmd_reject_start_session`** — Observed. `CEconProjectionClientNSC10::AnalyzeEconData`
   (`0x180234990`, case `0x103`) logs `nErrCategory` = payload 4..8 and `nErrCause` = payload 8..12, then calls
   `FUN_1802342d0`. For category 4 its jump table maps cause 1 → −415 `CONNECT_MAX`, 2 → −416 `CONNECT_MIRRORING`,
   3 → −402 `ILLEGAL_PROJECTORKEYWORD`, 4 → other user, 5/6 → −411 `PROJECTIONMODE`, 7 → −418 `DUPLEX_USER_ID`,
   **8 → −419 `ENGINE_ERROR_MPP_VERSION`** (`0x180234626`: `mov [rsp+0x6c],0xfffffe5d`). Category 3 → −405
   `APPLICATION_VERSION`. Names from `EMP_MPP.exe` enum `EMP_MPP.Model.Core.ErrorCode` (metadata Constant table).
2. **Capability framing** — Observed in `FUN_180003d60` (`EMP_NMANG.dll`). Types 1..8 have a u8 length; type 0 and
   types above 8 have a **u16 LE length**. The root record at payload offset 26 is type 0. LibreMP read record 10
   one byte off before this fix. Both projectors' payloads now parse to their last byte.
3. **Record 10 = `CapMultiPC`** — Observed. Bytes after the 3-byte header: flags (bit 0 supported, 1 moderator,
   2 deliver, 3 thumbnail, 4 FCN, 5 PIN code), max version, min version, max users, max displays.
   RESEARCHLAB `2f 02 02 32 04`; EBC0E9E5 **`03 01 01 32 04`** (versions 1..1).
4. **How the login uses it** — Observed. `CopyProjectorInfo` (`FUN_180019fe0`): info `+0x6a8` = 1, 3 when flags ≠ 0,
   7 when flags bit 1; `+0x137c` = max version; `+0x136f` = flags bit 3; `+0x1370` = flags bit 2.
   `CEconProjectionClientNSC10::SendEconConnect` (`0x180238a10`) then writes item `0x0F` = max users (from
   `PrepareConnectMaxUserNum`, `0x18027ff70`: the search reply's value, else the smallest record-10 max users),
   item **`0x0D` = min(max version, 3) only when `+0x6a8` bit 2 is set**, and item `0x26` = (`0x1000` if deliver,
   `0x1000` if thumbnail) for a single projector. LibreMP copied RESEARCHLAB's `0x0D = 2`; EBC0E9E5 supports only 1.
5. **Login item list** — Observed. After the projector address: u32 total size of the items, then items
   `u32 tag, u32 len, data` with **no item count** (`GetCreateExtSectionData` PJCON:0x2eba6; the parser
   `AnalysisExtData` loops until the size is used up). Items: UserID (tag 5, len `0x38`), projector list (tag 4),
   `0x0F`, `0x0D`, `0x26`. LibreMP once wrote the item count where tag 5 goes; with all 5 items the bytes match,
   so the RESEARCHLAB capture hid it. Without `0x0D` it wrote 4 (PJList) instead of 5 (UserID). Fixed 2026-12-12.

## 3d. Everything else the login and session depend on (checked 2026-11-20)

Same tools as §3c. Compared item by item with what iProjection would send to EBC0E9E5.

1. **Record 8 layout** — Observed (`FUN_180003d60` case 8, logger `FUN_18000ac80`). Data bytes 0, 1, 2 are flag bytes
   at `+0x18..0x1a`; **data byte 3 is the fourth flag byte** (`+0x20`): bit 0 BiDirectionalTCPKeepAlive, 1 RectScanlined,
   2 InteractivePenPositionCorrection, 3 ScreenType, 4 MPPInterruptConnectionToNP, 5 YConnectionExceptPanelSize,
   6 QRConnect, 7 PicConAuth. Bytes 4–5 are MaxRectDataSize. Byte 0 bit 1 DynamicResolutionChange, bit 4 RectWithHeader,
   bit 6 RequiredSeparatedUpdateRectCommand; byte 2 bit 1 ExProtocol, bit 2 SPRemote, bit 5 NotSupportNP.
   Earlier notes placed the keep-alive and QR flags in a "byte 8"; that was wrong.
2. **Login header** — Observed (`CEasyCommand::MakeReqConnect` `FUN_18021c210` fed by `SendEconConnect`). Payload byte 4
   connect type, 13 subnet mask, 17 gateway, 21 = 2, 22 timeout ÷ 1000 (15), **23 connect flags** (1 pause/resume,
   2 audio, 8 PicConAuth), 24/26 width/height, 28.. pixel format, **44 audio on, 45 audio format**.
3. **Audio format** — Observed. Record 7 = 2 bytes, then (encoding, parameter) pairs; encoding 0 skipped
   (`FUN_18000b290`, `FUN_18000b4c0`). If encoding 2 is listed: rate 44.1/22.05/11.025 kHz from parameter bits 6/5,
   16-bit if bit 3, stereo if bit 1 (`FUN_1801fa2a0..fa3c0`). Else encoding 1: rate from parameter bits 2–4 through the
   table 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000 (jump table at `0x18026ec74`), 16-bit if bit 1, stereo if
   bit 0 (`FUN_18026ebd0/eca0/ed20`). Byte 45 = rate code | 2 for 16-bit | 1 for stereo. The output format is
   `WAVE_FORMAT_PCM` (`CAudioControllerWin::StartCapture` "AUDIO_PROJECTOR"), converted with ACM, so 8-bit is unsigned.
   Packets: `0xC9` + `u32` length + data (`FUN_18024f050`). The audio channel is opened only when audio is on
   (`CEconProjectionClientNetwork::StartPCon`, `CProjector+0x800`).
4. **Keep-alive** — Observed. NSC10 clients run mode 2 (`+0xb4 = 2`, `FUN_18026d080`); `CKeepAlive::StartKeepAlive`
   (`FUN_180227930`) uses 5 s only when the controller's app type is 3 or 4 (`FUN_180012e60`, init struct offset `0x20`),
   which iProjection's main app never passes, so 15 s. The first send waits one interval
   (`UpdateSendPJKeepAliveTime(1)` at start); later sends of other commands reset it (`FUN_180229d40`, `FUN_180228200`).
5. **Not traced** — the `0x0108` status reply (built in `CProjectorManagerNSC10::AnalysisUserList`), login bytes 5–12
   (copied from RESEARCHLAB), and the 30 s unsolicited `0x0108` LibreMP sends.

## 3e. Second pass: Mac 4.04, Windows 4.10 and EasyMP 2.86 (2026-12-12)

Tools: REA 6.10.1 with Ghidra 12.2, `decompile-all` on Mac `EMP_PJCON`, `EMP_NMANG`, `EMP_ENGN`, `EMP_MCFD`
(C++ symbols), Windows 4.10 `EMP_PJCON.dll`, `EMP_NMANG.dll`, and EasyMP Network Projection 2.86
(`epson16189.exe`: `EMP_PJCON.dll`, `EMP_NMANG.dll`, `EMP_NSC.exe`; names from its own log strings).
Static reading only. Addresses: Mac `PJCON:0x…`, Windows `0x18…`, 2.86 `0x10…`.
O = Observed in code, I = Inferred, U = Unknown.

**Login and session (NSC10)**
- O: the login ext section is `u32 total`, then `u32 tag, u32 len, data` items. No item count
  (`GetCreateExtSectionData` PJCON:0x2eba6). See §3c item 5.
- O: 0x0102 byte 30 is never read, on Mac or Windows. A refusal is 0x0103 (category u32 @4, cause u32 @8).
  0x0102 byte 4 = keep-alive mode (0 TCP, 1 UDP, 2 TCP both ways); byte 5 bit 3 = "send the 36-byte
  identifier on 3621" (`AnalyzeEconData` PJCON:0x7a14c). RESEARCHLAB replies `01 01 00 00 02 08`: mode 2, bit set.
- O: the identifier goes out only when that bit is set (`StartPConPicture` PJCON:0x9367e). Its ID field is
  the projector-assigned user ID on NSC10, the PC IPv4 on the old path. I: EB-536Wi and PowerLite 4650 clear the bit,
  which is why PR #8 and PR #5 saw no identifier.
- O: 0x0016 u32 @4: 1 = pause, 0 or 3 = resume.
- O: 0x0108 goes once, after the first 0x010E, and is retried until 0x0109 / 0x010A. LibreMP answers every 0x010E
  and sends it every 30 s; this works on RESEARCHLAB and is left as is.

**Old dialect (NSC, EasyMP 2.86 and older projectors)**
- O: 2.86 always uses the old messages (`EMP_NSC.exe` sets application kind 0 at 0x46fc6d): login 0x0004
  (0x0012 when interrupting), reply 0x0005. No 0x010E / 0x0108 / 0x0110, no identifier on 3621.
- O: refusals 0x0008 (category u32 @4, cause @8), 0x0009 (interrupted), 0x000D (I: keyword mismatch), 0x0111.
- O: 0x0005: name at 4..36, state at 36, keep-alive mode at 37. No status byte is checked.
- O: 0x000A every 5 s (1 s in mode 1) (`CKeepAlive::StartKeepAlive` 0x1007af50).
- O: after 0x0005 the client waits for 0x0016 only when record 8 has PauseAndResume (byte 0 bit 2).
- O: login 0x0004 = the same 48-byte head as 0x0101 (`MakeReqConnect` 0x1008e8a0), with the PC netmask at 13 and the
  PC gateway at 17, one 26-byte record (MAC, keyword, projector IP), and a flat ext section (no item count):
  ClientResolution items only.
- O: capability record 1 byte 0 is the platform ID (9 = IM-L2 = PowerLite 4650; RESEARCHLAB 0x0b). PR #5's
  "version byte" is this ID, so it cannot pick the dialect.
- I: record 10 (MultiPC) marks NSC10: RESEARCHLAB, EBC0E9E5 and EB-536Wi send it and take 0x0101;
  PowerLite 4650 does not, and takes 0x0004. LibreMP uses this rule.
  Because it is inferred, Settings → Projector type (Automatic / Newer / Older) can override it (2026-12-12).
- I: only 0x0103 category 4 cause 3 and 0x000D can be fixed by a keyword. LibreMP offers the keyword sheet for
  those two only; other causes show the reason and Try Again (2026-12-12).

**Picture**
- O: META (`CProjectorNetwork::ChangeConfiguration` PJCON:0xed64) goes only when record 8 byte 0 bit 1
  (DynamicResolutionChange) is set, only at start and on a display change, not with every key frame.
  46-byte 0xCC form only when record 8 byte 3 bit 2 is set, else the 24-byte 0xC8 form. PR #5's 24-byte block is the
  0xC8 form for 1024×768 at 32 bpp. EBC0E9E5 (byte 3 = 0x51) gets 0xC8; RESEARCHLAB (0xd5) gets 0xCC.
- O: fit (`SetPicturePartition` PJCON:0x82d92 + `CalcMargin`; 2.86 `0x10069780`): the PC screen is padded to the frame
  aspect, scaled uniformly and centred. Square pixels, no overscan logic. Box x = (margin x / 2) × frame w / padded w.
  This gives the two captured boxes exactly: 1600×900 in 1024×768 = (0, 96, 1024, 576); 1600×1200 in 1280×800 =
  (106, 0, 1066, 800).
- O: frame size (`Capability::getDataWidth` PJCON:0x1740a): platform ≤ 4 = record 3 panel; else the panel when it equals
  record 4, else a literal 800 (U: maybe a decompiler artefact). Record 11 bit 0 = client-resolution table
  (0 640×480 … 11 1920×1080; full list in `target/re/out/report-media.md`).
- O: dirty areas (`CreateResizeRect` PJCON:0x846bc): 8×8 cells merged, then +16 px on every side for JPEG, clamped,
  start floored to 16, size rounded up to 16 with a 48 minimum, cut at the record 5 maximum (624×416).
- O: JPEG quality 80 by default, 30–50 under bandwidth pressure. No periodic full frame: a 500 ms idle resend of
  recently sent cells instead.
- O: audio packets are `C9` + u32 LE length + PCM, every 50 ms, only when audio is on. 2.86 sends nothing until the
  sound driver gives data.

**Hardware facts that the code does not explain**
- RESEARCHLAB shows the 1024×768 frame stretched to 16:9 and cuts ~5.5 % off each edge (grid and circle photos).
  iProjection has no code for this, so its own picture would look the same there. LibreMP keeps its measured
  `VISIBLE` / `PIXEL_ASPECT` fit and its 1024×768 frame (decision 2026-12-12).
- EB-536Wi (robinpecha, issue #7): record 3 = 1280×800, Windows sends 1280×800 frames with the square-fit box, and
  the projector shows the frame 1:1 (a round circle measured 23×23 cm). LibreMP now takes the frame from record 3
  and uses the square fit for every frame size except 1024×768 (2026-12-19).
  I: record 3 alone picks the size. iProjection also checks the platform (record 1) and record 4; no tested projector
  needs that yet.

## 4. Still unknown

- **Projector Keyword placement.** Not yet found in the code. LibreMP's placement (16 bytes after
  the MAC) still comes only from Rhino Security Labs' tool.
- The AES key exchange and which bytes are encrypted.
- The meaning of the 8 bytes at connect payload offset 5, and of the flag bytes at offset 44.
- Whether RESEARCHLAB accepts a different client resolution when the capability allows it.
- What iProjection does when a projector lacks `UniDirectionalTCPConnect`.

## 5. How to repeat

```bash
7z x iProV410Win_Web.exe 'InstDataX64/*'                     # nested CAB
7z x "InstDataX64/Epson iProjection Ver.4.10.msi"              # files named by MSI key
npx -y rea-agents@6.8.0 decompile-all EMP_PJCON.dll --output pjcon_c --provider ghidra
npx -y rea-agents@6.8.0 inspect-pe-imports EMP_PJCON.dll --format json
```

Function files: `pjcon_c/functions/<address>.c`. Addresses cited above are Ghidra addresses
(image base `0x180000000`).
