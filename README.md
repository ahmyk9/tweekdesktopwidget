<p align="center">
  <img src="assets/icon.png" width="96" alt="Tweek Notes icon">
</p>

<h1 align="center">Tweek Notes</h1>

<p align="center">
  Your <a href="https://tweek.so">Tweek</a> tasks as a sticky note on your Windows desktop.<br>
  <a href="https://github.com/ahmyk9/tweekdesktopwidget/releases/latest"><b>⬇ Download for Windows</b></a>
</p>

---

## Install

1. Download **`TweekNotes-Setup.exe`** from the [latest release](https://github.com/ahmyk9/tweekdesktopwidget/releases/latest).
2. Run it. No admin rights are needed.
   > Windows may show *"Windows protected your PC"* because the app isn't code-signed. Click **More info → Run anyway**.
3. Paste your Tweek API key when the note asks for it (see below). That's it.

Tweek Notes then lives in the system tray and can start with Windows. Find it in the Start Menu as **Tweek Notes**.

## Get your API key

In Tweek, open **Settings → API**, create a key and copy it. ([Tweek API docs](https://tweek.so/docs/api))

The key is saved in Windows Credential Manager on your PC and is only ever sent to Tweek.

## Using it

| Do this | To |
|---|---|
| Tick the circle | Mark a task done |
| Click a task | Open it in the Tweek desktop app |
| Right-click a task | Edit, move or delete it in the note |
| **+ add task** | Add a task to the shown day |
| ‹ › arrows | Go to the previous or next day (or someday list) |
| **someday lists ›** | Show your someday lists |
| Click the date | Jump back to today |
| ⚙ gear | Change the API key, theme, refresh interval and launch at startup |
| Drag the header / edges | Move or resize the note |
| Tray icon | Show/hide the note, refresh, settings, quit |

## Follows your Tweek settings

If the Tweek desktop app is installed, the widget follows its settings automatically:

- **Your tasks come straight from the Tweek app** while it's running: no API reads at all, and changes show up within a second or two. Repeating tasks are worked out the same way Tweek does. Ticking, adding, editing and deleting still go through the API, and when the Tweek app isn't running the widget fetches from the API as before.
- **Move uncompleted tasks** (and **Include recurring tasks**): unfinished tasks from the past week show on today. The widget only displays them there; Tweek moves them itself.
- Your **task order**: tasks appear in the same order as in Tweek.
- **Live updates**: when a task changes in the Tweek app (or syncs to it from your phone), the widget refreshes right away.
- **Sort timed tasks**, **Sort completed tasks** and **Hide completed tasks**.
- Your **date format** and **first day of the week**, used in the task editor.
- Your task **colors**, including custom ones, drawn as pills like in Tweek.
- Your **someday lists**: click **someday lists ›** at the bottom of a note, and use the arrows to flip between lists.

Tweek's public API doesn't share these settings, so the widget reads them from the Tweek app's local data on your PC. It only reads (never writes), and nothing it reads leaves your computer. Without the Tweek app, set them yourself under ⚙.

## FAQ

**Does it work offline?** Yes. It shows the last tasks it saw and catches up when you're back online.

**Will it use up my API limit?** It's careful. While the Tweek app is running it reads tasks from it and uses the API only for your edits. Otherwise it checks every 10 minutes by default (adjustable from 5 to 60), and it doesn't re-download days it fetched in the last few minutes.

**How do I uninstall it?** Use Windows **Settings → Apps → Tweek Notes → Uninstall**. To also delete its cache and settings, remove `%APPDATA%\TweekNotes`.

---

<details>
<summary><b>For developers</b></summary>

Built in pure Rust with [Slint](https://slint.dev). It has no webview and no JavaScript.

```powershell
cargo test             # unit tests (API client fixtures, dates, cache)
cargo run              # debug build
$env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=~"   # keep your user folder out of the exe
cargo build --release  # target\release\tweekwidget.exe
& "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" installer\tweeknotes.iss   # installer → dist\
```

You need Rust 1.85+ with the MSVC toolchain. [Inno Setup 6](https://jrsoftware.org/isinfo.php) is only needed for the installer.

| Path | What |
|---|---|
| `src/api.rs` | Tweek REST client |
| `src/worker.rs` | background network thread |
| `src/app.rs` | note windows, caching, refresh logic |
| `src/tray.rs`, `src/settings.rs` | tray icon and settings window |
| `src/tweek_local.rs` | read-only reader for the Tweek app's settings |
| `ui/` | Slint UI files |
| `installer/` | Inno Setup script |

</details>

Font: [Inter](https://rsms.me/inter/) (SIL Open Font License). Tweek Notes is an unofficial app and isn't affiliated with Tweek.
