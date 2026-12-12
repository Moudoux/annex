# Status screen font

`../src/status/font.bin` holds glyph bitmaps rasterised from **Noto Sans Light**
(`/usr/share/fonts/noto/NotoSans-Light.ttf`, Arch package `noto-fonts`) by `bake.py`: printable
ASCII, "…" and "’" at 22 and 36 px, digits at 160 px, as 8-bit alpha with metrics. It is the
font rtshell's UI resolves to on the Surface.

Noto Sans: Copyright 2022 The Noto Project Authors
(https://github.com/notofonts/latin-greek-cyrillic). Licensed under the SIL Open Font
License, Version 1.1 (https://openfontlicense.org). The full licence text must ship with any
redistribution of the baked bitmaps (not yet added: the Arch package installs no copy of the OFL).

Rebuild after changing sizes or characters:

    uv run --no-project --with pillow python crates/annex/fonts/bake.py
