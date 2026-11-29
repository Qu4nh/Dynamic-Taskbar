<p align="center">
  <img src="media/app-icon.png" width="88" height="88" alt="">
</p>

<h1 align="center">Dynamic Taskbar</h1>

<p align="center">
  <strong>A Windows 11 taskbar hub that adapts to what you're doing.</strong><br>
  Control playback, drop files, and see when your timers or AI agents need attention.
</p>

<p align="center">
  <a href="https://apps.microsoft.com/detail/9ND7X9SLXC4S">
    <img src="https://get.microsoft.com/images/en-us%20dark.svg" height="52" alt="Get Dynamic Taskbar from the Microsoft Store">
  </a>
  <br>
  <sub>Free on Microsoft Store · Windows 11 x64</sub>
</p>

<p align="center">
  <a href="#how-the-hub-adapts">How it works</a> ·
  <a href="#performance">Performance</a> ·
  <a href="https://github.com/Qu4nh/Dynamic-Taskbar/releases/latest">Download EXE</a> ·
  <a href="https://github.com/Qu4nh/Dynamic-Taskbar/issues/new/choose">Bugs &amp; ideas</a>
</p>

<p align="center">
  <img src="media/media-controls.png" alt="Dynamic Taskbar showing media playback and two active AI agents on the Windows 11 taskbar">
  <br>
  <sub>Now Playing and live AI activity in the same taskbar panel.</sub>
</p>

## How the hub adapts

Changing a track or checking an AI agent can pull you out of the window you're working in. Dynamic Taskbar uses spare space on the Windows taskbar to bring the relevant controls into view as you work. Hover or click to expand it.

| When you… | Dynamic Taskbar… |
| --- | --- |
| **Start playing music** | Surfaces Now Playing with playback controls and progress. A running timer can stay visible alongside it when space allows. |
| **Drag a file over the hub** | Brings the file shelf forward so you can drop the file and move it to another app later. |
| **Finish a focus session** | Shows a timer alert with options to add five minutes or dismiss it, then returns to the current activity. |
| **Run supported AI agents** | Brings detected activity from tools like Codex, Claude Code, and Antigravity together, including requests that may need attention and usage limits where available. |

The default Smart mode prioritizes live activity and falls back to your chosen idle widget, such as system stats or a clock.

| File shelf | Focus timer alert |
| :---: | :---: |
| ![File shelf with items ready to move into another app](media/file-shelf.png) | ![Finished timer alert above the compact taskbar hub](media/timer-alert.png) |

The hub also offers media controls with synced lyrics where available, a system monitor, and a quick launcher. Right-click the tray icon and choose **Settings** to adjust placement, width, and fullscreen behavior.

<details>
<summary>See Settings</summary>

![Settings for taskbar alignment, placement, width, and fullscreen behavior](media/settings.png)

</details>

## Performance

The native Rust app slows animation updates for simple playback progress and pauses them when the interface is still.

| Background CPU | Background RAM | Release executable |
| :---: | :---: | :---: |
| **0.065–0.071%** | **41.1–41.9 MiB** | **3.08 MB** |

*Measured on an Intel Core i7-10700K.*

## Contribute

[**Report a bug**](https://github.com/Qu4nh/Dynamic-Taskbar/issues/new?template=bug-report.yml) · [**Suggest a feature**](https://github.com/Qu4nh/Dynamic-Taskbar/issues/new?template=feature-request.yml) · [Browse issues](https://github.com/Qu4nh/Dynamic-Taskbar/issues)

Tell us what went wrong or what would make Dynamic Taskbar more useful in your day-to-day workflow.

If you’d like to contribute a code fix or feature, get in touch before starting so we can agree on the scope and contribution terms. [Contact Qu4nh on the Microsoft Store](https://apps.microsoft.com/detail/9ND7X9SLXC4S)

If the app saves you a few clicks, please **leave an honest Store review**, star this repository, or share it with someone who might find it useful. [Open Dynamic Taskbar on the Microsoft Store](https://apps.microsoft.com/detail/9ND7X9SLXC4S)

## License

Copyright © 2026 Qu4nh. All rights reserved. The source is available to inspect. Copying, modifying, reusing, or redistributing it requires written permission, subject to applicable law and GitHub’s terms. The Microsoft Store app is distributed under its own terms. [Source copyright notice](LICENSE)
