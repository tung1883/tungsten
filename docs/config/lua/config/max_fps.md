---
tags:
  - tuning
---
# `max_fps = 0`

Limits the maximum number of frames per second that wezterm will
attempt to draw.

Defaults to `0`, which on Windows matches the refresh rate of the monitor the
window is on (and is `60` elsewhere).

| Environment | Supported Since |
|-------------|-----------------|
| Wayland     | Ignored; instead, uses information from the compositor to schedule painting frames |
| X11         | {{since('20211204-082213-a66c61ee9', inline=True)}} |
| macOS       | {{since('20220903-194523-3bb1ed61', inline=True)}} |
| Windows     | {{since('20220903-194523-3bb1ed61', inline=True)}} |

