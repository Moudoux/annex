# Status screen font

`../src/status/font.bin` holds glyph bitmaps rasterised from **Noto Sans Light**
(`/usr/share/fonts/noto/NotoSans-Light.ttf`, Arch package `noto-fonts`) by `bake.py`: printable
ASCII, "…" and "’" at 22 and 36 px, digits at 160 px, as 8-bit alpha with metrics. It is the
font rtshell's UI resolves to on the Surface.

Noto Sans: Copyright 2022 The Noto Project Authors
(https://github.com/notofonts/latin-greek-cyrillic). Licensed under the SIL Open Font
License, Version 1.1 (https://openfontlicense.org). The full licence text, which must ship with
any redistribution of the baked bitmaps, is [OFL.txt](OFL.txt); the annex package installs it as
`/usr/share/licenses/annex/OFL.txt`. (Arch's `noto-fonts` package ships an Apache 2.0 text as its
`LICENSE`, not the OFL; `OFL.txt` is the standard OFL 1.1 text, identical to systemd's
`LICENSES/OFL-1.1.txt`, under the copyright line from the font's own name table.)

Rebuild after changing sizes or characters:

    uv run --no-project --with pillow python crates/annex/fonts/bake.py
