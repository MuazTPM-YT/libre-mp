# Hardware test sheet

Each test says what to do and which log line proves that it worked. The log is in
`~/.local/state/libremp/logs/` (macOS `~/Library/Logs/LibreMP`, Windows `%LOCALAPPDATA%\LibreMP\logs`).
Send the whole log file with every report. It holds no passwords or keywords.

Lines below are quoted as the log prints them. `…` stands for values that differ per projector.

## 0. Every projector (do this first)

1. Open LibreMP. Connect to the projector (QR code, Saved, or Projectors Nearby).
2. Cast for 2 minutes. Move a window, play a short video, type in a text editor.
3. Click **Stop Casting**.

Pass when the log has all of these, in this order:

- `[*]    Authenticating (login 0x0101, projector type Auto)...` (or `old login 0x0004`, see test 2)
- `[+]    Auth reply cmd=0x0102, … bytes` (old login: `cmd=0x0005`)
- `[+]    Video and aux channels open (identifier sent: …)`
- `  Frame 1: full …` and later `  Frame …: … part(s) …`
- `[cast] stream ended after … s: … frames, … KB sent, reason: Stopped`
- `[*] Goodbye reply: ["0x0105"]`

Also check by eye: the picture shows within 5 s, text is sharp, no stale blocks stay after a window moves, and the
projector clears the picture right after Stop.

Also copy the three `[+]    Capabilities`, `Audio record (7)` and `Multi-PC record (10)` lines into the report.

## 1. RESEARCHLAB (the projector the protocol was built on): no regression

- Test 0 passes with `login 0x0101` and `identifier sent: true`.
- Pass: `[cast] frame 1024x768, measured RESEARCHLAB fit`. The picture looks the same as before.
- Pause the picture from the projector (A/V mute or its pause/freeze key, if it sends one). Pass:
  `[*] Projector paused the picture`, then on resume `[*] Projector resumed the picture` and a `full` frame after it.
  If no such line shows, the projector does not tell the PC. That is fine; note it.

## 2. PowerLite 4650 or another EasyMP-era projector (PR #5): old login

- Test 0 passes with `old login 0x0004` and `Auth reply cmd=0x0005`.
- `identifier sent: false`.
- No `[+]    Sent 0x0108 response` lines.
- If casting fails: open **Settings → Projector type**, pick **Older**, try again, and send both logs.

## 3. EB-536Wi (issue #7): identifier and picture

- Test 0 passes with `login 0x0101`.
- Expected: `identifier sent: false` (the code says the projector decides; we expect EB-536Wi to say no).
  If it says `true` and the picture still shows, that is fine; note it.
- Pass: `[cast] frame 1280x800, square-pixel fit`.
- Show a circle drawn round on the PC. Measure it on the wall. Pass: it is round (Windows gave 23×23 cm), with
  nothing cut at the edges.
- Open **Settings → Picture**, pick **Fill**, cast again. Pass: `[cast] frame 1280x800, fill`, and the picture
  covers the whole wall image (the circle goes a little tall on a 4:3 PC screen).

## 4. A projector with the Projector Keyword on

1. Switch the keyword on in the projector's network menu. Connect without a keyword.
   Pass: the card says **Could not connect to …** and the main button is **Enter Keyword…**. Log:
   `[-]    Login refused (0x0103): … Projector Keyword is wrong or missing …`
2. Enter a wrong keyword. Pass: the same refusal again.
3. Enter the right keyword. Pass: test 0 passes. Log: `[eemp] -> login with keyword (4 chars, redacted), …`
4. Let a second computer present first, if the projector allows only one. Pass: the main button is **Try Again**,
   not Enter Keyword, and the log says why (for example `too many computers are already connected to it`).

## 5. Linux Wi-Fi join (NetworkManager)

1. Forget the projector's Wi-Fi in your system settings. In LibreMP, pick the projector's Wi-Fi under Projectors
   Nearby and type the right password. Pass:
   - `[wifi] add profile "…" (wpa-psk, no key stored by this step): exit status: 0`
   - The cast starts (test 0).
   - While it joins, run `ps -eo args | grep nmcli` in a terminal. The password must not show. Only
     `passwd-file /run/user/…/…` may show.
2. Stop, forget the Wi-Fi again, and type a wrong password. Pass: the password sheet shows the error once, the card
   behind it shows none, and the log has `[wifi] "…" did not join; rescanning and retrying once`.
3. Quit LibreMP while casting. Pass: `[wifi] going back to previous Wi-Fi "…"` and your old Wi-Fi comes back.

## 6. Windows and macOS (once per OS, any projector)

- Test 0 passes.
- Windows, joining a projector's Wi-Fi: `[wifi] netsh join wait result after … ms: …` shows a joined state.
  Afterwards, Windows must not jump back to the projector's Wi-Fi by itself.
- macOS: allow Screen Recording when asked. Known risk: `networksetup` gets the Wi-Fi password on its command line
  for a few seconds (`docs/NOTES.md`, Wi-Fi).

## 7. Two projectors of one model (only if you have them)

Two projectors with the same name on one network (for example two EB-536Wi). Pass: both show under Projectors
Nearby; after casting to each, both show under Saved; **Forget** asks first and removes only the one you picked.
