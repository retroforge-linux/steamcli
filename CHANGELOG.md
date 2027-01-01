# Changelog

## 0.1.16 — 2027-01-01

- `install --os OS --replace` swaps an installed version for another OS's. The
  one installed is removed only once the new one is known to exist, to be in the
  account's license and to fit in its place, so a refused swap leaves the game
  as it was. An uninstall followed by an install, the only way until now, lost
  it. The branch, the language and the DLC left out stay as chosen.

## 0.1.15 — 2027-01-01

- An install or update that doesn't fit on the disk is refused before anything
  is downloaded or changed (error `no_space`, with the figures in `space`). It
  used to run until the disk was full. What an interrupted download already
  wrote is not counted again, an update counts the files it replaces one by
  one, and other downloads running in the same library keep their space. A
  refused update leaves the game installed as it was.
- `install` and `update` take `--keep-free BYTES` (or `STEAMCLI_KEEP_FREE`): a
  download that would leave less than that free is refused too.

## 0.1.14 — 2027-01-01

- Linux games that use Steam Input get their controllers: `steamclient.so` reads
  them from `/dev/input`, with rumble, and applies the game's own layout for an
  Xbox pad. Until now such a game was told there is none (Half-Life 2). Windows
  games under Proton still get none this way and use their own support.
- Layouts are read as Steam writes them: the left stick is `joystick`, a stick
  can move like a mouse (`joystick_mouse`, by the time since the last frame and
  the layout's sensitivity), and an input with a long press does one or the
  other, not both.
- Buttons have Steam's numbers, so a game shows the right button's picture. All
  but the first six were four too high, and `ISteamController` has its own.
- `GetAnalogActionData` answers 13 bytes, as Steam does. It wrote 16, over 3
  bytes of a 32-bit Linux game's memory.
- zbus 5.19.3 and zvariant 5.15.3, for RUSTSEC-2026-0740, -0741 and -0752: a
  message could cut steamcli off from D-Bus or use up its memory.
## 0.1.13 — 2026-12-29

- Games built on old Steamworks SDKs get the interfaces of their own SDK. 118
  old versions had no slot list and borrowed a neighbour's, so a call could run
  another method. Batman: Arkham Asylum closed at start, because its
  `SteamClient011` answered nothing for the screenshots interface; past that,
  looking up a leaderboard would have run `ResetAllStats`. The slots are the
  ones Proton declares (SteamInRust fixed `SteamClient011` in ead145a). A method
  whose arguments were different then answers 0.
- Games built on Steamworks SDK 1.47-1.52 (2020-21) hear of their connections:
  `SteamNetworkingUtils003` and `SteamNetworkingSockets009` had a later SDK's
  slots, so setting the connection callback and running the callbacks answered
  nothing.
- `ISteamRemoteStorage::GetQuota` up to version 013 and
  `ISteamUGC::GetQueryUGCStatistic` up to 008 write the 32-bit numbers those
  versions have. They wrote 64 bits, over 4 bytes of the game's memory.
- `ISteamInventory::SetProperty` and `ISteamUGC::GetQueryUGCKeyValueTag`: their
  overloads are in a Linux caller's order, so each call runs its own one.
- A game's lobby can name the server its players are to join
  (`SetLobbyGameServer`, `GetLobbyGameServer`), also for a player who enters
  the lobby later.
- `ISteamNetworkingUtils` writes and reads players and addresses as text
  (`steamid:…`, `1.2.3.4:27015`), in the forms Valve's GameNetworkingSockets
  has. Games got nothing back and showed or sent whatever their buffer held.
- A frontend can show the keyboard a game asks Steam for:
  `game run --text-input SOCKET` or `STEAMCLI_TEXT_INPUT` (see the README).
  Without one the game is told there is no keyboard, as before.
- zbus 5.19.1, for RUSTSEC-2026-0724: a message with an unknown header field
  could cut steamcli off from D-Bus.

## 0.1.12 — 2026-12-22

- Installs, updates and `verify` use less CPU on ARM. Chunks and files are
  checked with the CPU's SHA-1 instructions where it has them (2.5-3.6x as fast
  on a Snapdragon 865), and chunks Steam packs with zstd are decoded by libzstd
  instead of ruzstd (4-6x). The Steamworks SDK Redist's install takes about a
  quarter less CPU time.

## 0.1.11 — 2026-12-19

- A game whose shared depots (Steamworks Shared, its runtimes) are installed
  first no longer shows its download as done when they finish: the progress
  went to 100%, then started again from 0 for the game's own depots (Stealth
  Inc 2).
- `ISteamUGC::CreateQueryAllUGCRequest`'s two overloads are in the order a
  Linux caller's vtable has them, page first, then cursor. A query by page ran
  the cursor overload, which read the page number as a pointer and crashed
  (Cities: Skylines at its main menu).

## 0.1.10 — 2026-12-17

- Steam copies of games that need a key from their publisher's launcher get it:
  steamclient answers `ISteamApps::RequestAppProofOfPurchaseKey` and
  `RequestAllProofOfPurchaseKeys` with the legacy CD key Steam keeps for the
  game and its DLC (what Steam's client shows as the game's "CD key"), asked
  from Steam with `ClientGetLegacyGameKey`. Ubisoft Connect checks it before a
  Ubisoft game starts ("We couldn't verify your access to this game"). A game
  only gets its own keys and its DLC's; keys are kept (0600) for starts without
  Steam and never logged.
- `ISteamApps::GetInstalledDepots` lists the depots installed for the game and
  its DLC, from the install record (`appmanifest_<appid>.acf`); before, it said
  none were (Assassin's Creed Mirage stayed on its splash screen). The answers
  every Steam client gives an ordinary account (no low-violence, cybercafe,
  free-weekend, family-shared or timed-trial copy, no DLC downloading, no
  steam:// command line) are now given on purpose, so they no longer show up as
  unanswered calls.
- `game run --install-dir <library>/steamapps/common/<game>` without `--library`
  uses the library that folder is in, not steamcli's own: the game's install
  record (its depots, DLC left out) and its `userdata` (Steam API saves,
  screenshots, Steam Input) come from there, the same `userdata` Cloud sync
  uses. Before, the game was told none of its depots was installed. The run's
  log names the install record read, or the path where none was found; if
  earlier runs left Steam API files in steamcli's own library, the log says
  where (nothing is moved).
- Games that use other apps' depots get them, as Steam installs them: a depot
  whose entry lists a manifest (Assassin's Creed Mirage's Ubisoft Connect, from
  app 1716750) goes into the game's folder; a shared install (`sharedinstall`,
  the Steamworks Common Redistributables' `_CommonRedist`) goes once into
  `steamapps/common/Steamworks Shared`, with app 228980's own install record,
  and the game names it in its `SharedDepots`. Updates fetch what a game is
  missing (also for games installed before), `update --check` counts them, and
  an uninstall removes a shared depot only when no other installed game uses
  it; the redistributables can't be uninstalled while games use them.
- A game with no library hero image shows its store screenshot there, as
  Steam's client does (Fable Anniversary).
- `steamcli apps survey` lists the apps you own that use other apps' depots or
  install scripts (named in app info, or flagged in an installed game's
  manifests). It changes nothing.
- Install records list their depots' install scripts (`InstallScripts`, depot
  to the script's path), as Steam's client writes them: the file each depot's
  manifest flags as its install script. A shared install's record lists the
  scripts in its folder (`Steamworks Shared/_CommonRedist/...`), so a launcher
  without Steam's client can run the DirectX, VC++ or XNA installers of the
  shared depots a game uses. Records of installed games get them at their next
  update.

## 0.1.9 — 2026-12-15

- DLC bought after a game was installed comes with its next update, as with
  Steam (`update --check` counts it as an update); before, only a first
  install took the DLC you own. `install --no-dlc` is remembered as Steam's
  `DisabledDLC`, so later updates leave that DLC out too, and the game is told
  it isn't installed.
- Workshop: `steamcli game run` downloads and updates the subscribed items
  before the game starts, as Steam does (before, a game found them only after
  asking for its subscriptions, and items were never updated). The game gets
  each item's update time from Steam, not the folder's, and when Steam doesn't
  list the subscriptions it goes by the items installed. `steamcli workshop
  sync <appid>` does the same outside a game.
- Games wrapped in Steam's DRM (SteamStub) start: steamcli answers
  `ISteamAppTicket`, giving the wrapper Steam's signed ownership ticket (Mega
  Man Legacy Collection 2). The ticket is kept for starts without Steam until
  it expires (21 days).
- A download stops at the first chunk that fails for good (every server, every
  try) instead of going through all the others first; the chunks already under
  way are kept, so the next attempt resumes after them. From SteamInRust
  e4c0f8a.

## 0.1.8 — 2026-12-10

- Older games start: the unnumbered `STEAMCONTROLLER_INTERFACE_VERSION` (2014
  SDKs) is answered, and an interface steamcli doesn't know gets a placeholder
  that answers 0, instead of nothing, which made an old `steam_api` give up
  ("Steam is Required", Braid).
- `steamcli game run` keeps a log of each run at
  `<data>/games/<appid>.log` (the run before as `.log.old`, 4 MiB at most) and,
  when the game ends, says which Steam calls it made that steamcli doesn't
  answer yet (`Interface::Method`, or an unknown interface).

## 0.1.7 — 2026-12-09

- `steamcli game run <appid> -- <command>` runs a game with steamcli answering
  its Steam calls, without Steam's client: achievements and stats, friends,
  rich presence, lobbies and P2P, leaderboards, auth tickets, Workshop,
  inventory, the server browser and game servers. The game loads steamcli's
  `steamclient.so` (SteamInRust's, built for Linux), which the release
  archives carry for Proton ARM64 and for 64- and 32-bit x86 games. Steam
  shows the game as played. Without a connection the game starts as the saved
  account; its stats and time played are sent the next time online.

## 0.1.6 — 2026-12-09

- `apps list --json` and `apps info --json` give each app's library art as
  URLs on Valve's CDN, in `art`: `portrait` (the library grid's capsule),
  `header`, `hero` and `logo`, each empty when Valve has none. They come from
  the store (`StoreBrowse.GetItems`, asked in the account's country), which
  has the portraits Valve made for old games, and from app info
  (`library_assets_full`, `header_image`), which has the logo and the art of
  games no longer sold. Steam's client is not needed for a game's art, and
  newer games' art, kept by Valve in hashed folders, is found. When the
  store cannot be asked, app info's art is given and the reason logged.

## 0.1.5 — 2026-12-09

- Downloads are faster on slow ARM CPUs: chunks are decrypted, decompressed
  and checked on every core at once; AES uses the ARMv8 crypto instructions
  when the CPU has them; LZMA chunks are decoded by the 7-Zip LZMA SDK (26.06,
  public domain) with its ARM64 assembly decoder; deflate goes through
  zlib-ng. On a Snapdragon 662 handheld a Hades download went from 49 to
  about 160 Mbit/s.

## 0.1.4 — 2026-12-09

- `update --check` (with app ids or `--all`) says which installed games an
  update would change, without downloading or writing anything and without
  waiting for an install that is running: each game is checked against the
  OS, branch and language it was installed with. The JSON `result` has one
  entry per game: `app_id`, `name`, `update`, `branch`, `build_id`,
  `latest_build_id`, `download_bytes` (when app info gives every size), or
  an `error` (`code`, `message`) for a game that couldn't be checked; such
  a game doesn't fail the others or the command.

## 0.1.3 — 2026-12-08

- `apps info` gives `frame_tso`: whether Valve's Steam Frame test runs the
  game with FEX's x86 memory ordering (TSO) on ("1") or off ("0"); empty
  when the test says nothing.
- `shaders fetch <appid>` downloads Steam's shader pre-cache (Vulkan
  pipeline caches) as Steam's client does: the bucket every GPU shares and
  the bucket of each engine the game has recorded pipelines for, into
  `steamapps/shadercache/<appid>/fozpipelinesv6`. A bucket already there at
  its current version is skipped; one Steam doesn't have is no error. While
  steamcli installs the same game, it fails with `busy` (and the other way
  round).

## 0.1.2 — 2026-12-08

- Linux programs and scripts are made executable by their first bytes (an
  ELF header or `#!`) as well as by the manifest's flag, which many depots
  leave out: Valve's FEX tool, the Steam Linux Runtimes and games such as
  Megabonk had none of their programs executable. `verify` fixes an app
  installed before.

## 0.1.1 — 2026-12-08

- `apps info` shows the app's launch entries (`config/launch`: executable,
  arguments, working folder, type, and the OS, architecture, branch and DLC
  they are for); `--json` has them as `launch`, so a frontend can start an
  installed game without Steam's client.
- `apps info` shows what Valve's Deck and Steam Frame tests run the game with
  (`deck_runtime`, `frame_runtime`: "native" or a Proton), and on Valve's compatibility tool
  lists (apps 891390 and 3043620) the games mapped to a tool
  (`tool_mappings`), so a frontend can pick the build Steam would.

## 0.1.0 — 2026-12-08

First release: static binaries for Linux on x86_64 and aarch64 (musl, no
dependencies but a CA bundle).

- **Login** through a local web page (password and Steam Guard, or a QR
  code for the Steam app), or in the terminal; the login is kept in the
  system keyring or a 0600 file. `whoami`, `logout`.
- **Library**: `apps list` (owned games, applications and demos), `apps
  info` (platforms, branches, depots, Cloud quota).
- **Installs** into a Steam-layout library (steamcli's own, or an existing
  Steam library with `--library`): `install` (Linux version when there is
  one, `--os`, `--branch`, `--language`, owned DLC), `update` (changed
  chunks only; `--all`), `verify`, `uninstall`, `installed`. Downloads stop
  on Ctrl-C and resume.
- **Steam Cloud**: `cloud list`, `cloud sync` (both ways, against the last
  sync; conflicts wait for `--prefer local|remote`; a save is only lost on
  your say) and `cloud delete`. Saves go where Steam on Linux puts them,
  Proton prefixes included.
- **`--json`**: a JSON Lines event stream (results, progress, login state
  with the QR code as a PNG, warnings, errors with stable codes) for
  frontends.
