# Preview panel

The inspector (right-hand panel, `F10`) previews a file before it is opened.
Preparation happens on a worker thread; the GTK main thread only uploads ready
textures and runs one small playback timer.

## What gets a preview

| Kind | Rendering |
| --- | --- |
| PNG, JPEG, WebP, AVIF, BMP, TIFF, ICO, SVG | Still image, scaled and cached by the thumbnailer |
| GIF, APNG, animated WebP | Played frame-by-frame with gdk-pixbuf animation timing |
| MP4, MKV, WebM, AVI, MOV, MPEG, OGV, TS, … | Sampled at up to 12 evenly spaced scenes, played as a 5-second looping clip |
| MP3, FLAC, OGG, WAV, M4A, Opus, AAC, WMA | Waveform image in the theme's accent colour, plus duration/codec |
| TTF, OTF, TTC, OTC, WOFF, WOFF2, PFB, PFA | Live font specimen in the file's own family |
| PDF | First page, with page count when `pdfinfo` is installed |
| Text and source files | Scrollable snippet, respecting the "text previews" setting |

Every card carries a small badge (`ANIMATED`, `VIDEO · 5s CLIP`, `FONT`, …) and
a caption with dimensions, duration, codec and size where available. Video
previews also show progress through the sampled clip. Files with no backend keep
the normal file icon.

## Design decisions

- **Animated images play whole.** GIF/APNG timing comes from the image itself,
  so the preview looks exactly like the file. Frames are downscaled to 720 px
  before upload so large animations stay smooth.
- **Video is a glance, not a player.** Extracting one frame every few hundred
  milliseconds across the whole timeline shows what is *inside* a film without
  decoding it end-to-end. Twelve input seeks are much cheaper than a full
  transcode, and frames are cached on disk.
- **Fonts are rendered by Pango.** The file is registered with the process'
  fontconfig configuration and the specimen is built from Pango attributes, so
  it stays crisp at any scale and follows the active theme instead of being a
  baked-in bitmap.
- **Nothing hard-fails.** Missing `ffmpeg`, `ffprobe`, `fc-scan`, `pdfinfo` or a
  codec produces an explanatory card or a still thumbnail, never an empty pane
  or an error dialog.

## Caching

- Still images reuse the thumbnail cache (`~/.cache/delve/thumbnails`, 512 MiB
  budget).
- Video frame strips and audio waveforms live in
  `~/.cache/delve/previews`, keyed by path, size, modification time, accent
  colour and a format version. This cache has its own 512 MiB budget and evicts
  old entries, never entries less than two minutes old.
- Pending work for a previous selection is dropped: the inspector bumps a
  generation counter on every selection change, and results from older workers
  are ignored.

## Files

- `src/preview.rs` — classification, probing and asset generation.
- `src/inspector.rs` — `PreviewStage`, playback timer, specimen and captions.
- `src/thumbnails.rs` — still-image and PDF rendering shared with the grid.
