# Changelog

## 0.1.46 — 2027-01-01

- Edits and albums follow photos when you move them. Large JPEG previews load faster.

## 0.1.45 — 2026-12-31

- The photos stay in place while the grid changes its number of columns. The Assistant says that it only opens a photo when nothing changes.

## 0.1.44 — 2026-12-31

- The Assistant shows which photo it wants to use. The button that copies text found in a photo stays visible in small windows.

## 0.1.43 — 2026-12-30

- Selection highlights follow the outline of the subject. Library thumbnails look sharper.

## 0.1.42 — 2026-12-30

- The first window uses your chosen light or dark colors immediately. The app also redraws more reliably with software rendering.

## 0.1.41 — 2026-12-29

- Photos and videos you import from a server folder are complete, even when the file has just grown.

## 0.1.40 — 2026-12-29

- Photos tells you when a folder you import has no photos or videos.

## 0.1.39 — 2026-12-29

- Month and year labels are centered below their cover photos.

## 0.1.38 — 2026-12-29

- When you resize a photo, Photos explains that width and height must each be at least one pixel. It now distinguishes this from the maximum dimensions and the 64 megapixel limit.

## 0.1.37 — 2026-12-28

- Search for a photo using spaces in place of hyphens, dots or underscores.

## 0.1.36 — 2026-12-28

- Leaving a search clears it so you can browse all your photos again.

## 0.1.35 — 2026-12-26

- In full screen, the app reaches every edge of the screen.
- Pictures in full screen are shown without an outline.

## 0.1.34 — 2026-12-26

- A photo and a video are shown as one Live Photo only when they belong together.
- Text fields have an edit menu, and text and glass are drawn more cleanly.

## 0.1.33 — 2026-12-23

- Recently deleted keeps photos you delete for 30 days, so you can bring them back.
- Open camera RAW, JPEG XL, TGA and Photoshop images, and photos larger than 64 megapixels.
- Save videos, cutouts and copies in any folder.
- Photos asks before unsaved edits are dropped, and keeps an unfinished crop when you switch tabs.
- An import skips photos you already have and says when the disk is full.
- Library folders have their own page in Settings.
- Everything in the app grows with the text size you choose in Settings.
- Menus are calmer and wide enough for their text, and tooltips appear only where an icon needs explaining.
- The new texts are available in all supported languages.

## Unreleased

- Settings has its pages in a sidebar, and every setting has an icon and a row of its own.
- Importing skips files that are already in the import folder with the same content, and says how many.
- Importing to a full disk says so in plain words.
- An unfinished crop is still there after looking at another editor tab.
- The message that Photos is finishing its work stays until the window closes.
- Photos can be deleted. They stay in Recently deleted for 30 days, where they can be recovered or deleted for good.
- An empty library or album page has a picture, a title and a line of explanation, like in the other apps.

## 0.1.32 — 2026-12-22

- Source folders show their real names and ask before one is removed.
- Messages go away on their own, and folder access errors are clearer.
- Importing one photo now says one item.
- Double-clicking Remove on a folder no longer skips the confirmation, and the question now shows which folder it is.

## 0.1.31 — 2026-12-21

- Enforce single-writer ownership across GUI, background worker, and --add-folder launches, and carry in-flight work and forwarded intents across worker-to-GUI handoff.

## 0.1.30 — 2026-12-20

- Keep headless Assistant background worker headless on empty startup single-instance wake.

## 0.1.29 — 2026-12-20

- Add headless Assistant tools to search photos, list albums, open, and add to albums.

## 0.1.28

- Open About in Settings to see the app version, licence, website and source code.

## 0.1.27

- This update includes enzUI support for clearing search fields and more even borders around full-width content.

## 0.1.26

- Screen readers can now see and read the app.
- The app now uses the 26.08 Freedesktop runtime.

## 0.1.25

- The app command is now enzim-photos, and integration with the desktop uses the dev.enzim service names.

## 0.1.24

- The app ID is now dev.enzim.Photos.

## 0.1.23

- The gallery uses a shorter, single titlebar fade so more of each photo stays visible.

## 0.1.22

- Save confirmations show the file name when the desktop portal hides the destination folder.

## 0.1.21 — 2026-12-12

- Refresh the library when a source drive connects or disconnects.

## 0.1.20 — 2026-12-12

- Print in the viewer sends the edited photo to the print dialog.

## 0.1.19 — 2026-12-12

- Large libraries show their first thumbnails within seconds and use less memory while importing, browsing and editing. Scrolling long lists reuses the rows already on screen, software rendering skips hidden work, and keyboard focus stays visible on selected rows and highlighted cards.

## 0.1.18 — 2026-12-12

- Opens faster and uses less memory.

## 0.1.17 — 2026-12-10

- Interface and accessibility improvements.

## 0.1.16 — 2026-12-09

- Maintenance release with an updated compression library. Photos works the same as before.

## 0.1.15 — 2026-12-06

- Photos opens AVIF images and plays animated GIF, WebP and PNG images in the Flatpak. Capture times now respect the time zone recorded by the camera.

## 0.1.14 — 2026-12-04

- Smart tools: open them from the sparkle button or by right-clicking a photo. Select the main subject, find objects and tap anything to outline it, then copy it or save it as a transparent PNG. Find text in a photo and copy it.
- AI requests show their progress, can be cancelled, and wait briefly when the AI service is busy instead of failing.

## 0.1.11 — 2026-12-02

- Large galleries scroll and discover JPEG photos faster. Pinch to zoom and drag to pan photos on a touch screen.

## 0.1.10 — 2026-12-02

- Local AI controls and notices use the app's selected language.

## 0.1.9 — 2026-12-02

- Photos and thumbnails load more smoothly in large libraries.

## 0.1.5 — 2026-11-30

- Translate the app into the supported desktop languages.

## 0.1.2

- The selected tab has stronger contrast, so it’s easier to see which photo view you’re in.

## 0.1.0 — initial release

- Local photo/video browsing, virtual albums, favorites and native transfers.
- Reversible image editing and exports that preserve originals.
- Video and motion-photo playback and editing.
- Optional Immich browsing, search and additive transfers.
- enzUI Alpha 0.1, system/theme fonts and English, German and Arabic interfaces.
