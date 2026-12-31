# Changelog

## 0.1.1 — unreleased

- The menu of the tray icon opened a second time when it was closed.
- The tray icon disappeared for good when Explorer restarted.
- A damaged settings file is kept as `settings.toml.broken`, and settings survive a power cut.
- The selected row of a dark list can be seen while the keyboard is in the search box.

## 0.1.0 — 2026-12-30

- Query service for other tools (`lbf_ipc::find`: search under a folder, folder sizes) while LBF Find runs.
- Optional indexing service (`--install-service` / `--uninstall-service`, runs as `--service`): FSCTL_ENUM_USN_DATA listing of
  NTFS drives → index over a local named pipe (first-instance, local-only, server PID checked); other users’ profiles,
  `$Recycle.Bin`, `System Volume Information` and `$Extend` left out; sizes/dates filled in afterwards.
- In-process index: parallel walk of all fixed drives (no admin needed), ReadDirectoryChangesW live updates, binary snapshot for instant restarts, ~120 B/item.
- Query language: folded substring (case/diacritics/Persian-Arabic variants), wildcards, a|b, !x, ext:, type:, size:, dm:, path:, file:, folder:; parallel matcher (1.6 M items in 5-20 ms).
- Virtual result list (millions of rows), open / open folder / copy path / copy name / preview with LBF Glance, global hotkey, tray, start with Windows, English and Persian UI.
- Launcher mode (Alt+Space): apps (AppsFolder), ~40 Settings pages (en+fa names), system commands, lbf-calc-core calculations, files, web search; prefix/word/initials ranking with launch-count learning.
- Not yet: live USN-journal updates from the service (folder watching is used), raw-MFT sizes, regex, Explorer context menu hosting, launcher plugins.
- Checked before the first release (2026-12-30), fixed: changes made while the index was being built were missed; when Windows
  reported lost changes, nothing was done about it (now the index is built again); files whose names differ only in accents
  or in Persian and Arabic letters were mixed up; excluding `Temp` also hid `Template`; a damaged index file crashed every
  start; dates were in UTC; large folders that arrive at once no longer hold up searches.
- Results of an earlier index can no longer point to other files; a file that is gone is reported; `docs\report` searches
  the path; a silent program can no longer block the query service.
- 60,000 files created at once: all in the index 0.2 s after the last one. 1.8 million files: 11 s for the first index.
- The indexing service is not offered by default until it has been tried on more computers.
