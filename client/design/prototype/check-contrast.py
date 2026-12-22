# Measures rendered contrast in the white-cover stress shots: the brightest backdrop pixel in a text-free patch of each
# surface against the label and secondary text colours. Coordinates are CSS px times scale.
import json
from pathlib import Path

from PIL import Image, ImageColor

HERE = Path(__file__).resolve().parent
TOKENS = json.loads((HERE.parent / 'tokens.json').read_text(encoding='utf-8'))


def rgb(key):
    return ImageColor.getrgb(TOKENS[key])[:3]



def lin(c):
    c /= 255
    return c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4


def lum(p):
    return 0.2126 * lin(p[0]) + 0.7152 * lin(p[1]) + 0.0722 * lin(p[2])


def ratio(a, b):
    x, y = sorted((lum(a), lum(b)), reverse=True)
    return (x + 0.05) / (y + 0.05)


CASES = [
    ('stress-day-phone-home', 'day PC controls', (230, 866, 332, 890), 2),
    ('stress-day-phone-sheet', 'day sheet', (372, 372, 395, 392), 2),
    ('stress-day-tv-home', 'day TV search', (916 * 1.5, 28 * 1.5, 925 * 1.5, 40 * 1.5), 2),
    ('stress-phone-home-white', 'PC controls', (230, 866, 332, 890), 2),
    ('stress-phone-home-white', 'destinations', (180, 108, 290, 130), 2),
    ('stress-phone-home-white', 'search', (352, 45, 356, 52), 2),
    ('stress-phone-home-white', 'library heading', (120, 588, 245, 612), 2),
    ('stress-phone-home-white', 'game title and host', (280, 416, 380, 486), 2),
    ('stress-day-phone-home', 'day game title and host', (280, 416, 380, 486), 2),
    ('variant-phone-home-hc', 'HC game title and host', (280, 416, 380, 486), 2),
    ('oled-phone-home', 'OLED game title and host', (280, 416, 380, 486), 2),
    ('stress-phone-home-white', 'Resume', (42, 516, 94, 544), 2),
    ('stress-day-phone-home', 'day Resume', (42, 516, 94, 544), 2),
    ('variant-phone-home-hc', 'HC Resume', (42, 516, 94, 544), 2),
    ('stress-phone-sheet-white', 'sheet', (372, 372, 395, 392), 2),
    ('stress-tv-stream-white', 'stream menu', (1090 * 1.5, 40 * 1.5, 1130 * 1.5, 70 * 1.5), 2),
    ('stress-tv-stream-window-white', 'stream menu, cross-window', (1090 * 1.5, 40 * 1.5, 1130 * 1.5, 70 * 1.5), 2),
    ('stress-tv-stream-white', 'stats capsule, label only', (150, 38, 250, 42), 2),
    ('stress-tv-game-white', 'TV game header', (900 * 1.5, 130 * 1.5, 1100 * 1.5, 160 * 1.5), 2),
    ('stress-tv-game-white', 'TV game row', (800 * 1.5, 480 * 1.5, 1000 * 1.5, 486 * 1.5), 2),
]
bad = 0
for shot, what, box, scale in CASES:
    with Image.open(HERE / 'shots' / f'{shot}.png') as image:
        if image.size != ((3840, 2160) if 'tv-' in shot else (824, 1830)):
            raise ValueError(f'{shot} has unexpected dimensions {image.size}')
        patch = image.crop(tuple(int(v * scale) for v in box)).convert('RGB')
    day = what.startswith('day')
    hc = what.startswith('HC')
    prefix = 'day.' if day else 'hc.' if hc else ''
    px = (min if day else max)(patch.get_flattened_data() if hasattr(patch, 'get_flattened_data') else patch.getdata(), key=lum)
    action = what.endswith('Resume')
    key = 'color.onMoon' if action else 'color.label'
    a = ratio(rgb(prefix + key if prefix + key in TOKENS else key), px)
    b = ratio(rgb(prefix + 'color.labelSecondary'), px)
    floor = 7 if hc else 4.5
    flag = '' if a >= floor and (b >= floor or action or 'label only' in what) else 'FAIL'
    bad += bool(flag)
    ink = f'action {a:5.2f}' if action else f'label {a:5.2f}  secondary {b:5.2f}'
    print(f'{what:30s} worst {px}  {ink} {flag}')
print('fails:', bad)
raise SystemExit(bool(bad))
