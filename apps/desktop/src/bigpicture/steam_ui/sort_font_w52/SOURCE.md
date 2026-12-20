# Android Open Source Project Droid Sans Fallback — W52 scoped subset

This independently licensed font is **modified by Aurora ARM64**. Only the
five visible glyphs for the measured library sort label and the outlining
engine's Han reference characters are retained. It is neither a Steam font
nor an observed Steam installation file. No assets, pixels, or typefaces were
extracted from Steam. The face is registered only in a private egui family.

- Source: [AOSP android-4.4.4_r2.0.1 DroidSansFallback.ttf](https://android.googlesource.com/platform/frameworks/base/+/android-4.4.4_r2.0.1/data/fonts/DroidSansFallback.ttf)
- Original AOSP Git blob: `2b75113962a47a66274144a4fa0d6ae52b5d7db7`; SHA-256 `05d71b179ef97b82cf1bb91cef290c600a510f77f39b4964359e3ef88378c79d`; 3,939,852 bytes.
- [Original notice and Apache License 2.0](https://android.googlesource.com/platform/frameworks/base/+/android-4.4.4_r2.0.1/data/fonts/NOTICE) accompany the subset as `NOTICE-AOSP.txt`, unmodified; SHA-256 `38751245389e1e23f73e6f5384b5cbe7fa972cc4410c5adc9c04b082a0b9561a`.
- Derivative: `DroidSansFallback-W52.ttf`; SHA-256 `32f3f607ca20f04ac1323e4c28536c3abef40b9aa619069ed019f7be34a4c57b`; 17,836 bytes, 85 Unicode code points.
- Original font names, copyright and license names are retained, except
  the explicit modification declaration in Windows Unicode name ID 10,
  langID 0x0409. Font hinting is retained. No third-party runtime dependency
  is added by the subset.

To reconstruct using the pinned input and fontTools 4.58.0:
use `TTFont(..., recalcTimestamp=False)`; use `fontTools.subset.Options`
with `hinting=True, retain_gids=False, recalc_timestamp=False,
name_IDs=['*'], name_languages=['*'], name_legacy=True,
layout_features=['*']`; `populate(unicodes=...)` using the following
hexadecimal code points in ascending order, then `subset`. Set name ID 10
using platformID 3, platEncID 1, langID 0x0409 to the following exact text,
then save:

> Aurora ARM64 modified subset of Android Open Source Project Droid Sans Fallback 2.55b. Retains the reference library sort-label glyphs and supporting Han hint references. Apache License, Version 2.0; see the accompanying NOTICE-AOSP.txt.

`4E2A,4E3A,4E3B,4E9B,4EBA,4ED6,4EE5,4EEC,4F60,4F86,500B,5011,519B,5230,53CB,540C,548C,56D7,56E0,5728,5730,5927,597D,5B83,5BF9,5C0D,5C31,5DF2,5E2D,60F3,610F,613F,6211,65E2,65F6,661F,662F,6642,666F,6703,6709,6765,6B63,6C11,70BA,7167,73A9,73B0,73FE,7406,751F,7528,7530,7576,770B,7740,7F6E,8005,80FD,81EA,8230,8457,88E1,8981,8AAA,8BF4,8ECD,8FC7,8FD8,8FD9,8FDB,9019,9032,904E,9053,9084,90A3,914D,91CC,958B,96F7,9732,9762,987E,9F4A`

The support glyphs correspond to the horizontal Han top/bottom samples and
normal-width references (田, 囗) used by FreeType's public auto-fitter:
[Han extent input](https://skia.googlesource.com/third_party/freetype2/+/a37e11c379adf2435469e9a3511c6113861a651b/src/autofit/afblue.dat#543),
[normal Han width inputs](https://android.googlesource.com/platform/external/freetype/+/f720f0dbcf012d6c984dbbefa0875ef9840458c6/src/autofit/afscript.h).
They are not additional rendered labels.

Downstream binary distribution must include the intact notice/license copy.
