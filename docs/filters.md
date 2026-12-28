# CRT effects

In the library, select the Twin logo and choose **Display**. During a game, open **HOME → Settings → Display**. The [display settings guide](install.md#display-settings) shows where to change the picture for one game.

**CRT effect** starts at **Off**. Use the arrows to compare two CRT designs. Both work on any screen. During a desktop game, the picture pauses so you can compare the same frame.

| Slot mask | Aperture grille |
| --- | --- |
| [![A sunset with soft colour edges and staggered phosphor slots](images/filters/tv.png)](images/filters/tv.png) | [![The same sunset with sharper edges and fine vertical stripes](images/filters/monitor.png)](images/filters/monitor.png) |
| Staggered rows of phosphor slots soften colour edges. Bright details have a slight glow. | Fine vertical phosphor stripes keep lettering and thin lines sharp. |

These are close-ups of the same original 240-line test pattern at 1440 × 1080 on Linux. Both use **Standard** strength. Open either image at full size or [see the picture with the effect off](images/filters/off.png).

## Adjust the picture

You can use upscaling and a CRT effect together. In this Linux example, **FSR 1.0 upscaling** enlarges the picture and **Slot mask** adds the CRT pattern.

![Display settings with FSR 1.0 upscaling, Slot mask and Standard CRT strength selected](images/rewiind-upscaling.png)

- **CRT strength** appears when you choose an effect. Start with **Standard**, then try **Light** or **Strong**.
- **Upscaling** stays available with either effect. On Linux and Windows you can use FSR 1.0 with Vulkan. On supported Macs you can choose MetalFX. In the browser, choose Spatial. Upscaling applies when the picture needs enlarging.
- **Internal resolution** changes how much detail the game draws. Scanlines follow the original line count. They fade in a small window to avoid uneven bands. The menus stay sharp.
- To keep a setting for one title, select **This game** before editing. Choose **Save** to keep the changes. To go back to the library default, select **Use global setting** on that row and save.

For background on CRT beams and phosphor masks, see [*Flat panel display signal processing*](https://research.tue.nl/files/1861238/200612229.pdf#page=35) and [Libretro’s CRT guide](https://docs.libretro.com/shader/crt_royale/).
