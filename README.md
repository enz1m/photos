# Photos

A local-first photo library and reversible editor built with
[enzUI](https://github.com/enz1m/enzui). Browse your collection, organize albums,
and edit or export copies while keeping originals unchanged.

[Photos on enzim.dev](https://enzim.dev/apps/photos)

<table>
  <tr>
    <td align="center">
      <a href="docs/screenshots/basic-light.png"><img src="docs/screenshots/basic-light.png" width="200" alt="Photos — Default · Light"></a>
      <br><sub>Default · Light</sub>
    </td>
    <td align="center">
      <a href="docs/screenshots/basic-dark.png"><img src="docs/screenshots/basic-dark.png" width="200" alt="Photos — Default · Dark"></a>
      <br><sub>Default · Dark</sub>
    </td>
    <td align="center">
      <a href="docs/screenshots/lavender.png"><img src="docs/screenshots/lavender.png" width="200" alt="Photos — Lavender · Adjustments"></a>
      <br><sub>Lavender · Adjustments</sub>
    </td>
    <td align="center">
      <a href="docs/screenshots/sage.png"><img src="docs/screenshots/sage.png" width="200" alt="Photos — Sage · Photo information"></a>
      <br><sub>Sage · Photo information</sub>
    </td>
  </tr>
  <tr>
    <td align="center">
      <a href="docs/screenshots/ember.png"><img src="docs/screenshots/ember.png" width="200" alt="Photos — Ember · Crop"></a>
      <br><sub>Ember · Crop</sub>
    </td>
    <td align="center">
      <a href="docs/screenshots/lagoon.png"><img src="docs/screenshots/lagoon.png" width="200" alt="Photos — Lagoon · Context menu"></a>
      <br><sub>Lagoon · Context menu</sub>
    </td>
    <td align="center">
      <a href="docs/screenshots/precision.png"><img src="docs/screenshots/precision.png" width="200" alt="Photos — Precision · Album"></a>
      <br><sub>Precision · Album</sub>
    </td>
    <td align="center">
      <a href="docs/screenshots/comfort.png"><img src="docs/screenshots/comfort.png" width="200" alt="Photos — Comfort · Image viewer"></a>
      <br><sub>Comfort · Image viewer</sub>
    </td>
  </tr>
</table>

Click a screenshot to enlarge. Example photography from [Unsplash](https://unsplash.com/license).

## Features

- Scrollable photo and video library, date views, search, favorites and albums.
- Reversible crop, rotation, resize and color adjustments, with undo and redo.
- On-device smart tools: select a photo's subject, outline any object with a tap,
  copy it or save it as a transparent PNG, and copy text found in a photo, when
  the corresponding enzimOS AI models are installed.
- Native drag and drop between the library, albums and other applications.
- JPEG, PNG, WebP, TIFF, HEIC and more; optional host decoders add camera RAW,
  AVIF, JPEG XL and Photoshop composites.
- Video and motion-photo playback, trimming and source-resolution frame saving.
- Optional Immich connections, albums, search and additive upload/download rules.
- Desktop/theme fonts, light and dark themes, and English, German and Arabic.

## Install with Flatpak

Run these commands on an x86-64 Linux desktop with Flatpak.

```sh
flatpak remote-add --user --if-not-exists enzim https://flatpak.enzim.dev/enzim.flatpakrepo
flatpak install --user enzim dev.enzim.Photos
```

If the launcher opens an older build, see [Flatpak troubleshooting](https://enzim.dev/docs/apps#install-with-flatpak).

## Build and run

Linux, Rust **1.99.1**, a C compiler, pkg-config, and the native Wayland,
GStreamer, curl/OpenSSL and fontconfig development libraries are required.
Minimum supported Rust is **1.95**. The repository selects the development
toolchain automatically. Use a Vulkan driver or Mesa software renderer.

On Arch Linux, the native prerequisites include `base-devel pkgconf wayland
libxkbcommon fontconfig gstreamer gst-plugins-base-libs curl openssl libheif`.
Install GStreamer codecs for the media formats you use. See
[media support](docs/FORMAT_SUPPORT.md) for optional image decoders and limits.

```sh
git clone https://github.com/enz1m/photos.git
cd photos
cargo fetch --locked
cargo build --locked
cargo run --locked
```

The framework uses the public [enzUI source](https://github.com/enz1m/enzui)
tag and pinned enzim foundation forks. No framework submodule or sibling checkout
is needed. Wayland is enabled by default; add `--features x11` for an X11 build.

## Library and data

Photos reads `~/Photos` by default. Added folders are read in place; imports,
exports and cleaned copies create new files without overwriting existing ones.
Albums, favorites and edit recipes are stored separately from originals in
`$XDG_STATE_HOME/enzim-photos/catalog.json` (normally
`~/.local/state/enzim-photos/catalog.json`). Invalid or newer catalogs are preserved
rather than replaced. Gallery previews use bounded memory and a configurable
disk cache; source images are never the cache.

Open **Smart tools** with the sparkle button in a photo's title bar or from the
photo's context menu. **Find objects** outlines what it finds and adds labels to
the Photos catalog; the normal search matches those labels. To search labels by
meaning, enable **Search by description** in Photos Settings › General and
choose it after typing a query. Photos ranks the results on the device and
keeps embeddings only for the current search. The tools work on the photo as
displayed, with its edits, and never change the original.

The app follows the shared enzUI theme and per-app override for
`dev.enzim.Photos`. Press F1 for keyboard shortcuts. Pass a local image path to
open its viewer directly, or `--add-folder FOLDER` to register a library source.
The desktop portal supplies native file/folder dialogs, with an in-app fallback.

Linux “Open With” uses the [desktop entry](assets/dev.enzim.Photos.desktop)
and [supplemental MIME definitions](assets/dev.enzim.Photos-mime.xml). Desktop
integration installs these in the standard applications and MIME directories
and refreshes their caches. They advertise supported image and video formats;
optional decoders still depend on the host. Installing an association does not
make Photos the default viewer. Opening a local file starts the image viewer
with its sidebar hidden, including requests sent to an already running instance.


[Photo services](docs/PHOTO_SERVICES.md) explains Immich connections, keyring
storage and transfer behavior. Remote transfers are opt-in and additive;
deletions and edit recipes are not mirrored.

## Development

```sh
cargo fmt --all -- --check
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

Tests use disposable libraries. The optional live-service check is
ignored until configured; the normal suite does not contact a real photo account.
Keep personal libraries and local review data outside version control.

Licensed under [MIT](LICENSE).
