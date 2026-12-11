# OCR golden pages

Four pages with a known transcript, rendered with `ffmpeg`'s `drawtext` filter:

- `zh-clean.png` / `zh-clean.txt` — Chinese body text at A4 proportions.
- `zh-long.png` / `zh-long.txt` — Chinese lines wide enough to hit the
  recogniser's width limit.
- `en-clean.png` / `en-clean.txt` — English body text.
- `en-long.png` / `en-long.txt` — long English lines.

The degradation cases in `tests/ocr_quality.rs` (scaled, JPEG, low contrast,
rotated, embedded in a PDF) are derived from these at run time, so the transcript
stays the same and the fixtures stay small.

Regenerate with the WenQuanYi Zen Hei font (the images only contain rendered
pixels, not the font):

```bash
gen() { # textfile out size fontsize x y spacing
  ffmpeg -hide_banner -loglevel error -y -f lavfi -i "color=white:s=$3" \
    -vf "drawtext=fontfile=/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc:\
textfile=$1:fontcolor=#202020:fontsize=$4:x=$5:y=$6:line_spacing=$7" \
    -frames:v 1 "$2"
}
gen zh-clean.txt zh-clean.png 1240x1754 30 80 100 14
gen zh-long.txt  zh-long.png  1240x1754 24 80 100 22
gen en-clean.txt en-clean.png 1240x1754 28 80 100 18
gen en-long.txt  en-long.png  1240x1754 20 80 100 22
```
