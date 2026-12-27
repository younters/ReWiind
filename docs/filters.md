# CRT filters

Open the ReWiind icon in your menu bar or system tray and choose **Display Settings…**. You can also press **F10** on Linux and Windows or use **File** on macOS. Choose **Filters** between **Back** and **Save**. You can also get there from the Twin button in the library under **Display**.

If a desktop game is running, ReWiind pauses it and shows the effect on the current frame. Choose **This game** or **All games** before editing. Try the arrows beside **CRT filter**, then set **Filter strength** to **Light**, **Standard** or **Strong**. Select **Save** to keep the changes. **Back** returns to Display with the edits still pending. Back out of Display without saving to discard them.

## Compare the presets

These are the same part of an original 240-line test pattern displayed at 1440 × 1080 on Linux. Each picture shows the Standard setting. Open an image at its original size to see the phosphor pattern. [View the same scene with filters off](images/filters/off.png).

| Living room TV | Studio monitor |
| --- | --- |
| [![Soft sunset colours with a faint glow along the horizon](images/filters/tv.png)](images/filters/tv.png) | [![Sharper edges with fine vertical stripes](images/filters/monitor.png)](images/filters/monitor.png) |
| Softer colour edges and a little light spill around bright details. | A fine vertical grille keeps text and fine lines sharp. |
| **Arcade** | **Scanlines** |
| [![Staggered phosphor dots and stronger colours](images/filters/arcade.png)](images/filters/arcade.png) | [![Horizontal scanlines without a colour mask](images/filters/scanlines.png)](images/filters/scanlines.png) |
| A coarser dot pattern, stronger lines and richer colours. | Horizontal lines without a colour mask. The lightest option. |

## How it works

- **Off** is the default. Each CRT preset handles its own smoothing. Switching it off restores your previous picture smoothing and sharpness choices.
- Internal resolution and widescreen still work. The scanlines follow the game’s original line count. At the same window size a 480-line picture has finer lines than a 240-line picture.
- The lines fade in smaller windows to avoid flicker and uneven bands. Try full screen if the effect looks subtle. The HOME menu stays sharp.
- If a game has its own filter setting, choose **Use global setting** on that row and save to follow the library setting again.

These are original effects inspired by different types of displays. For background on beam shape and phosphor masks, see [the section on CRTs in *Flat panel display signal processing*](https://research.tue.nl/files/1861238/200612229.pdf#page=35) and [Libretro’s CRT guide](https://docs.libretro.com/shader/crt_royale/).
