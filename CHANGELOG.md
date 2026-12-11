# What's new in Connection Tracker

Changes you will notice, newest first.

## 2.1

- **Start with Windows** and **Start in system tray** checkboxes in Settings.
- **Single-instance launch**: opening Connection Tracker while it is already
  running brings the existing window to the front (including restoring it from
  the system tray).
- **Remembered time range and window placement**: remembers the selected chart
  range (`1m`, `10m`, `1h`, or `24h`) and restores your window size, position,
  and maximized state across monitors (including mixed-DPI setups).
- **Scrollable probe address list**: keeps a compact probe region in Settings
  that scrolls only when needed instead of growing the window.
- **Reset settings**: one button in Settings restores default probes, log
  folder, startup options, chart scale/range, and window size.

## 2.0

### A new window

- The window has been redesigned to show only what matters: the chart, a list
  of recent outages, and one line with the current response time.
- Everything is one click away. Pick how much time the chart shows with
  `1m`, `10m`, `1h` or `24h`, and pick the chart's height with `auto`, `50`,
  `100`, `250` or `1000` milliseconds.
- The only colour is red, and it always means the same thing: your connection
  was down.
- The window follows your Windows light or dark setting.
- Times are shown the way you have set them in Windows, for example `5:16 PM`.
- Text and the chart are sharp on high-resolution screens and when you move
  the window between screens.

### A clearer chart

- Each bar shows the fastest and slowest response in that period, with the
  average marked. Hover over a bar to see the exact numbers.
- You can look back over a whole day.
- Outages are marked on the chart in red and listed underneath with when they
  started and how long they lasted.
- The line at the bottom shows the latest response time, the range and the
  average for the period on screen, and how many checks got no reply.

### Settings

- You can choose which addresses are checked. Add your own, remove the ones
  you don't want, and keep between one and eight. Each address shows whether
  it is answering.
- Addresses on your own network, such as your router, are marked `local`.
  They are shown in Settings but don't count toward outages or response
  times, so those always describe your internet connection.
- You can choose the folder where log files are saved. They still go to your
  Documents folder unless you change it.

### Outages

- An outage now means that none of the internet addresses answered. Before,
  a single missed reply from one address was treated as an outage, which
  caused false alarms.

### Tray icon

- A new icon replaces the gear.
- The tray icon shows a red mark while your connection is down, so you can
  tell without opening the window.

### Logs

- The outage log is now added to as outages happen. Before, the whole file was
  rewritten every few minutes, and a failed save could lose it.
- Saving your samples now goes to the log folder and tells you where the file
  is. If the file cannot be saved, you get a message instead of the app
  closing.
- Times in the log files are now written in a standard form that other
  programs can read, for example `2026-12-09T16:32:00.352-05:00`. They are
  still in your local time. If you have a script that reads the old logs, it
  will need a small change.

### Lighter on your computer

- Connection Tracker uses less memory, and less still while it sits in the
  tray. It keeps one day of history however long it runs, so its memory use no
  longer grows over time.

### Removed

- The `Close` button. Use the window's own close button.
- The boxes for typing the chart's lowest and highest values. Use the height
  buttons instead. The chart now always starts at zero.

## 1.8.3

- The startup message now shows the version number of the installed app.

## 1.8.2

- Updated the components the app is built from.
- Saving your chart settings is more reliable.
- Available for 64-bit Windows.
