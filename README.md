# iBot

Talk to your Windows PC and have it click, type and scroll in your apps for you. iBot is a free, open-source desktop agent for Windows that works with the AI model you choose: Anthropic, OpenAI, Google Gemini, OpenRouter, or a local model through Ollama or LM Studio.

> Not affiliated with, endorsed by or connected to OpenAI. "Skydive" is used here only to describe what this project is an alternative to.

## Built on Freefall

The repository is still named skydive-for-windows; the app itself is called iBot. Inside the code, the Python brain and the Rust crates keep Freefall's names so fixes from Freefall can still be merged.

iBot is a Windows-focused fork of [Freefall](https://github.com/walidboulanouar/freefall), an MIT-licensed voice and screen agent for macOS. Freefall's original README, including the Python brain, its model providers and its safety rules, is kept in [FREEFALL-README.md](FREEFALL-README.md). Both copyright notices are in [LICENSE](LICENSE).

## Status

Preview. The Windows client has been type-checked but not yet run on a real Windows PC, so expect rough edges and report what you find in Issues.

| Feature | Status |
|---|---|
| Plans each task with the model you pick | Works (from Freefall's brain) |
| Screen capture, full screen or one app only | Built, needs testing on Windows |
| Acts inside an app without moving your pointer (background mode) | Built, needs testing on Windows |
| Dry run: shows what it would do, clicks nothing | Built, needs testing on Windows |
| Esc twice stops everything | Built, needs testing on Windows |
| Confirmation before sending, deleting, buying or paying | Works (from Freefall's brain) |
| Push-to-talk voice: hold Ctrl+Space, speak, let go | Built, needs testing on Windows |
| Tray app: lives in the notification area, picks dry run or background mode, starts the brain for you | Built, needs testing on Windows |
| Real mouse and keyboard control (Drive), only after you say yes in a prompt | Built, needs testing on Windows |
| On-screen marker: a blue ring where it is about to click (or would, in dry run), hidden from screen capture | Built, needs testing on Windows |
| Installer (iBot-x.y.z-x64.msi) built and checked by GitHub Actions | Works on GitHub's Windows machines |

## Use it

[Download the iBot installer](https://github.com/sachdevvv87/skydive-for-windows/releases/latest/download/iBot-x64.msi) and double-click it. It isn't signed yet, so if Windows warns you, click More info, then Run anyway. Then open **iBot** from the Start menu. It sits in the tray, next to the clock. Hold Ctrl+Space, say what you want done, and let go. A notification tells you what happened. Right-click the tray icon to pick a mode: dry run (shows what it would do), background (acts inside apps without moving your pointer) or Drive (uses your real mouse and keyboard, and asks your permission first, every time iBot starts). Set your model key first, for example `setx ANTHROPIC_API_KEY "your key"`, then sign out and back in.

## Try it from source (terminal, dry run)

Needs Windows 10 or 11 (x64), [Rust](https://rustup.rs) with the MSVC toolchain, Visual Studio Build Tools, and Python 3.11 or newer. Clone to a short path such as `C:\sfw`, because Windows linker paths over 260 characters fail.

```powershell
git clone https://github.com/sachdevvv87/skydive-for-windows C:\sfw
cd C:\sfw
python -m venv .venv
.venv\Scripts\pip install -e .
$env:ANTHROPIC_API_KEY = "your key"
.venv\Scripts\freefall serve
```

In a second terminal:

```powershell
cd C:\sfw
cargo run --release --manifest-path clients\Cargo.toml -p freefall-windows --bin ibot -- --text "open Notepad and type hello"
```

To speak instead of typing, use `-- --voice`, then hold Ctrl+Space and talk. Dry run is the default, so it shows what it would do and touches nothing. Add `--mode background` to let it act inside apps without moving your pointer. Press Esc twice to stop.

Keys are read from environment variables (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY` and others) and never written to disk.

## What leaves your computer

Your screen (or one app's windows in Private mode), your voice while you hold the talk key, and the text of the app being acted on, sent only to the model provider you picked. Password fields are never read. There is no telemetry. Use a local model if nothing should leave your PC.

## License

MIT. See [LICENSE](LICENSE).
