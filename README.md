# LBF Find

**Instant search for every file and folder on your drives** — part of [LBF Tools](https://github.com/LBF-Tools).

[فارسی](README.fa.md)

Press **Ctrl+Alt+F** (or Win+Alt+F) and type. Results appear as you type — a query over 1.6 million files takes
about 5–20 ms.

| Query | Finds |
|---|---|
| `report` | names containing "report" — case-, accent- and Persian/Arabic-letter-insensitive (`resume` finds `Résumé`, `كتاب` finds `کتاب`) |
| `report ext:pdf;docx` | …with those extensions |
| `type:image dm:week` | images modified in the last week (`type:` image, video, audio, doc, archive, code, exe) |
| `size:>1gb`, `size:<10kb` | by size |
| `docs\report` | by path: anything with a `\` is looked for in the whole path |
| `path:projects file:` / `folder:` | by full path; files or folders only |
| `holiday\|trip !draft` | either word, without "draft" |
| `*.log`, `img_20??*` | wildcards |

**Enter** opens, **Ctrl+Enter** opens the folder, **Ctrl+C** copies paths; right-click for more (including
*Preview with LBF Glance*). Up/Down move between the search box and the list.

### How it works
- **Everything is indexed**: all fixed drives, including hidden and system files (folders Windows doesn't let a normal
  user read are skipped). An optional exclude list lives in `settings.toml`
  (`exclude = ["D:\\Backup"]`).
- The first index is built by a parallel directory walk (~1.6 M items in ~8–13 s on an NVMe drive), kept current with
  change notifications, and snapshotted to disk so the next start shows results immediately while it re-checks in the
  background.
- Memory: about 120 bytes per indexed item (≈ 190 MB for 1.6 M items); the window itself uses ~3 MB.

### Launcher (Alt+Space)
A second hotkey opens a one-line launcher: **apps** (classic and Store), **Settings pages** (English or Persian
names: `wifi`, `dark mode`, `نمایشگر`), **commands** (lock, sign out, sleep, restart, shut down, empty Recycle Bin —
confirmed first), **calculations** (`5 km in mi`, `1403/10/01 + 45 days`; Enter copies the result), **files** from the
index, and web search. Matching understands prefixes, word starts and initials (`vsc` → Visual Studio Code) and
learns what you launch most. `lbffind --launcher` opens it from a shortcut.

Command line: `lbffind [query]`, `--background`, `--roots "C:\a;D:\b"`.  `--launcher`.
- **Fast indexing service (experimental, off by default):** set `offer_service = true` in `settings.toml`, then tray menu →
  *Fast indexing service…* installs a small Windows service (one
  administrator prompt) that reads the NTFS file tables, so the index of every drive is ready in about a second instead
  of a full scan; sizes and dates follow in the background while you already search. The service binary lives in
  Program Files, talks only to local programs over a pipe that cannot be impersonated, and leaves out other users’
  private folders and system folders. Remove it from the same menu.
- **For other tools:** while it runs, LBF Find answers searches from other LBF tools (LBF Files uses it for instant
  search and folder sizes) over a local, per-user pipe — see `lbf-ipc`.

## Install

Portable: download the zip from [Releases](https://github.com/LBF-Tools/lbf-find/releases), extract it anywhere and run
`lbffind.exe`. The program is not signed yet, so Windows SmartScreen may warn on first start; `SHA256SUMS` on the release
page lets you check the download.

## Uninstall

1. If you installed the fast indexing service, remove it first: right-click the tray icon → **Fast indexing service…**.
2. Right-click the tray icon, untick **Start with Windows** if it is ticked, then choose **Exit**.
3. Delete the folder you extracted it to.
4. To delete your settings and data too, delete `%APPDATA%\LBF\find` and `%LOCALAPPDATA%\LBF\find`, as far as they exist.

With a file named `portable` next to the program, its data is in the `data` folder there instead. Preferences shared by all LBF
tools are in `%APPDATA%\LBF\common.toml`.

[Code signing policy](https://github.com/LBF-Tools/.github/blob/main/CODE_SIGNING.md) · [Privacy](https://github.com/LBF-Tools/.github/blob/main/PRIVACY.md)

MIT License.
