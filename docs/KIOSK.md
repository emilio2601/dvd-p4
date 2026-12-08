# Kiosk

On Linux, run `./target/release/dvd-p4-host kiosk /dev/sr0` for a full-screen
player with host decoding. The default drive is `/dev/sr0`. This mode needs
a Linux optical-drive node, a display, and audio output. It does not use P4
decoding or ISO images. Give the user read access to the drive.

Insertion starts the disc's first-play sequence. The shell stays open for
loading, errors, and disc changes. Escape stops and keeps the session for
Resume. Left/Right and Enter select Resume, Start over, DVD menu, or Eject.
Start over runs first-play again. Space pauses. D toggles title, chapter,
and elapsed time. Pause and resume show status and time for three seconds.
E opens or closes the tray when the drive supports it. Close a manual tray
by hand. Enter retries a failed disc. Q quits. The kiosk accepts all input
from the keyboard. See the [playback controls](CLI.md#playback-controls).

After 60 idle seconds, the no-disc, open-tray, and stopped screens show a
bouncing logo. The first key wakes the screen without selecting an action.
A paused film does not start the screensaver. Resume lasts for the current
session; eject, restart, and quit discard it.

The 720 × 480 design canvas fits a 4:3 picture, including composite pixel
shape. Install DejaVu Sans Bold or set `DVDP4_UI_FONT` to a TrueType font.
The shell accepts standard-input lines `play`, `restart`, `menu`, `eject`,
`left`, `right`, and `quit`. During playback, it forwards `stop`, `pause`,
`resume`, `display`, `menu`, `up`, `down`, `left`, `right`, `enter`, and
`eject` to its child. Errors go to standard error.

The shell reads Linux UAPI `linux/cdrom.h`: `CDROM_DRIVE_STATUS`, `CDS_*`,
`CDSL_CURRENT`, `CDROMEJECT`, `CDROMCLOSETRAY`, and `CDROM_LOCKDOOR`.
Drive commands run outside the UI thread. Before eject, the shell stops and
reaps its playback child; it allows two seconds before forced termination.

Encrypted discs use the [CSS credentials](CSS.md#key-supply) from
the shell environment.
