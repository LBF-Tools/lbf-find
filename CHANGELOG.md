# Changelog

## 0.1.0 — unreleased

- Query service for other tools (`lbf_ipc::find`: search under a folder, folder sizes) while LBF Find runs.
- Optional indexing service (`--install-service` / `--uninstall-service`, runs as `--service`): FSCTL_ENUM_USN_DATA listing of
  NTFS drives → index over a local named pipe (first-instance, local-only, server PID checked); other users’ profiles,
  `$Recycle.Bin`, `System Volume Information` and `$Extend` left out; sizes/dates filled in afterwards.
- In-process index: parallel walk of all fixed drives (no admin needed), ReadDirectoryChangesW live updates, binary snapshot for instant restarts, ~120 B/item.
- Query language: folded substring (case/diacritics/Persian-Arabic variants), wildcards, a|b, !x, ext:, type:, size:, dm:, path:, file:, folder:; parallel matcher (1.6 M items in 5-20 ms).
- Virtual result list (millions of rows), open / open folder / copy path / copy name / preview with LBF Glance, global hotkey, tray, start with Windows, English and Persian UI.
- Launcher mode (Alt+Space): apps (AppsFolder), ~40 Settings pages (en+fa names), system commands, lbf-calc-core calculations, files, web search; prefix/word/initials ranking with launch-count learning.
- Not yet: live USN-journal updates from the service (folder watching is used), raw-MFT sizes, regex, Explorer context menu hosting, launcher plugins.
