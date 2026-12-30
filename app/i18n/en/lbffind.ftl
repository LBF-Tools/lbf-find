app-title = LBF Find
tray-tip = LBF Find — { $hotkey } to search
search-cue = Search all files and folders…  (try: report ext:pdf, type:image dm:week, size:>1gb, path:projects)
col-name = Name
col-folder = Folder
col-size = Size
col-modified = Modified
indexing = Indexing… { $count } items
indexed = { $n ->
    [one] 1 item
   *[other] { $count } items
}
results = { $n ->
    [one] 1 result
   *[other] { $count } results
} in { $ms } ms
query-help = Filters: ext: type: size: dm: path: file: folder:  ·  a|b = either  ·  !word = without  ·  * ? wildcards
open = Open
open-folder = Open folder
copy-path = Copy path
copy-name = Copy name
preview = Preview with LBF Glance
menu-show = Search
menu-rebuild = Rebuild index
menu-autostart = Start with Windows
menu-about = About LBF Find
menu-exit = Exit
launcher-title = LBF Find — Launcher
launcher-cue = Apps, settings, commands, calculations, files…
launcher-hint = Enter runs · ↑↓ choose · Esc closes · try: notepad, wifi, dark mode, 5 km in mi, lock
kind-calc = Copy result
kind-app = App
kind-setting = Settings
kind-command = Command
kind-file = File
kind-web = Web
web-search = Search the web for
confirm-signout = Sign out now? Unsaved work in open apps may be lost.
confirm-sleep = Put the computer to sleep now?
confirm-restart = Restart the computer now? Unsaved work in open apps may be lost.
confirm-shutdown = Shut down the computer now? Unsaved work in open apps may be lost.
indexed-filling = { $count } items · filling in sizes and dates…
menu-service = Fast indexing service…
service-install-ask = Install the LBF Find indexing service?
    It reads the file tables of your NTFS drives, so the index is ready in about a second instead of a full scan. It runs in the background as a Windows service and needs administrator rights once, to install. Other users' private folders stay hidden.
service-remove-ask = Remove the LBF Find indexing service? Find will scan folders itself again.
gone = No longer there: { $path }
