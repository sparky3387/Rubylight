#!/usr/bin/env python3
"""Builds the pictures and short films of both READMEs from real captures.

    python docs/media/build_readme_media.py <captures> [console] [browser] [couch] [mcp-demo] [nightjar] [mcp]

<captures> holds what the capture steps wrote:

    console/stills/<page>-<dark|light>.png   node docs/media/capture_readme.cjs <captures>/console stills
    console/browser/browser-{play,guest}.png node docs/media/capture_readme.cjs <captures>/console browser
    console/tour/frame-*.jpg, frames.txt     node docs/media/capture_readme.cjs <captures>/console tour
    console/mcp-demo/frame-*.jpg, frames.txt node docs/media/capture_readme.cjs <captures>/console mcp-demo
    couch/1920x1080-switches-on-focused.png  RUBYLIGHT_COUCH_MENU_DUMP_DIR=<captures>/couch cargo test ...
    android/                                 Android JVM previews with NIGHTJAR_PREVIEW_OUTPUT=<captures>/android
    desktop/                                 NIGHTJAR_SHOTS=<captures>/desktop, desktop-ui screenshot tests

Everything shown is a demo: the console runs against made-up answers (no host, no token, no address), Nightjar
plays its bundled sample scene with a made-up library. Nothing here is a measurement.

Outputs: docs/media/readme/ (Rubylight) and client/docs/assets/readme/ (Nightjar). Needs Pillow and FFmpeg.
"""
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

REPO = Path(__file__).resolve().parents[2]
HOST_OUT = REPO / 'docs/media/readme'
NIGHTJAR_OUT = REPO / 'client/docs/assets/readme'

# Console pages the README shows, each in the dark and the light theme.
CONSOLE_STILLS = [
    'home', 'stream', 'details', 'games', 'game', 'displays', 'settings',
    'workstations', 'access', 'active', 'mcp-settings', 'mcp-active',
    'devices', 'clips', 'coop', 'sessions',
]
CONSOLE_BORDERS = {'dark': '#2b3140', 'light': '#d8dce4'}

NIGHTJAR_STILLS = {
    'desktop-home': 'desktop/games.png',
    'desktop-work': 'desktop/work-attached.png',
    'desktop-game': 'desktop/game-1280x800.png',
    'desktop-pcs': 'desktop/pcs.png',
    'desktop-settings': 'desktop/settings-1280x800.png',
    'desktop-controls': 'desktop/settings-section-3-1280x800.png',
    'desktop-center': 'desktop/control_center.png',
    'tv-home': 'android/hero/tv.png',
    'tablet-home': 'android/hero/tablet.png',
    'handheld-home': 'android/hero/handheld.png',
    'handheld-light': 'android/hero/day.png',
    'phone-home': 'android/hero/home-phone-running.png',
    'phone-game': 'android/game_detail.png',
    'phone-settings': 'android/settings.png',
    'phone-work': 'android/work/phone-fixture-workspace.png',
    'control-center': 'android/hero/control-center.png',
}

# Use captures of the actual pages throughout. Keep their aspect ratios when switching devices.
NIGHTJAR_FILM = [
    'desktop-home', 'desktop-work', 'desktop-pcs', 'desktop-settings', 'desktop-controls',
    'desktop-center', 'tablet-home', 'tv-home', 'handheld-home', 'control-center',
]
HOLD = 2.65
CROSSFADE = 0.32


def ffmpeg(*args):
    subprocess.run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-y', *map(str, args)], check=True)


def duration(path):
    out = subprocess.run(['ffprobe', '-v', 'error', '-show_entries', 'format=duration', '-of', 'csv=p=0', str(path)],
                         check=True, capture_output=True, text=True).stdout
    return float(out.strip())


MAX_LOSSLESS_STILL_BYTES = 185_000


def still(source, target, width=1600, quality=91, *, border=None):
    image = Image.open(source).convert('RGB')
    if image.width > width:
        image = image.resize((width, round(image.height * width / image.width)), Image.LANCZOS)
    if border:
        ImageDraw.Draw(image).rectangle((0, 0, image.width - 1, image.height - 1), outline=border, width=1)
    target.parent.mkdir(parents=True, exist_ok=True)
    if border is not None:
        image.save(target, 'WEBP', quality=quality, method=6, lossless=True)
        if target.stat().st_size > MAX_LOSSLESS_STILL_BYTES:
            image.save(target, 'WEBP', quality=92, method=6, lossless=False)
    else:
        image.save(target, 'WEBP', quality=quality, method=6, lossless=False)
    print(f'{target.relative_to(REPO)}  {image.width}x{image.height}  {target.stat().st_size // 1024} KB')


MAX_ANIMATED_BYTES = 2_500_000


def animated(source, target, width, fps, quality):
    """The inline version: an animated WebP GitHub plays in the README itself (<= 2.5 MB)."""
    for cur_width, cur_fps, cur_q in (
        (width, fps, quality),
        (width, fps, max(42, quality - 12)),
        (min(width, 880), min(fps, 12), max(38, quality - 18)),
        (min(width, 800), min(fps, 12), 34),
        (min(width, 720), min(fps, 10), 28),
    ):
        ffmpeg('-i', source, '-vf', f'fps={cur_fps},scale={cur_width}:-2:flags=lanczos', '-c:v', 'libwebp_anim',
               '-lossless', 0, '-q:v', cur_q, '-compression_level', 6, '-loop', 0, '-an', target)
        if target.stat().st_size <= MAX_ANIMATED_BYTES:
            break
    size = target.stat().st_size
    if size > MAX_ANIMATED_BYTES:
        raise RuntimeError(
            f'{target.relative_to(REPO)} is {size} bytes, exceeding MAX_ANIMATED_BYTES ({MAX_ANIMATED_BYTES})'
        )
    print(f'{target.relative_to(REPO)}  {size // 1024} KB')


def encode_screencast(frames_txt, mp4_target, webp_target, *, webp_width=1000, webp_fps=10, webp_quality=64):
    ffmpeg('-f', 'concat', '-safe', 0, '-i', frames_txt, '-vf', 'fps=30,format=yuv420p',
           '-c:v', 'libx264', '-preset', 'slow', '-crf', 18, '-movflags', '+faststart', '-an', mp4_target)
    print(f'{mp4_target.relative_to(REPO)}  {mp4_target.stat().st_size // 1024} KB  {duration(mp4_target):.1f} s')
    animated(mp4_target, webp_target, webp_width, webp_fps, webp_quality)


def console(captures):
    for name in CONSOLE_STILLS:
        for theme, border in CONSOLE_BORDERS.items():
            src = captures / f'console/stills/{name}-{theme}.png'
            if src.exists():
                still(src, HOST_OUT / f'console-{name}-{theme}.webp', border=border)
    tour_txt = captures / 'console/tour/frames.txt'
    if tour_txt.exists():
        encode_screencast(tour_txt, HOST_OUT / 'console-tour.mp4', HOST_OUT / 'console-tour.webp')


def browser(captures):
    for name in ('browser-play', 'browser-guest'):
        src = captures / f'console/browser/{name}.png'
        if src.exists():
            still(src, HOST_OUT / f'{name}.webp', width=1600, quality=90)


def couch(captures):
    """Composites the real 8.0 CPU-rasterized Couch Menu panel over the 16:9 Redline backdrop."""
    dump = captures / 'couch/1920x1080-switches-on-focused.png'
    backdrop_path = REPO / 'client/site/assets/redline.webp'
    if not dump.exists() or not backdrop_path.exists():
        return
    src_dump = Image.open(dump).convert('RGBA')
    # Measure exact obsidian panel bounding box (produced deterministically by couch_menu_model).
    w, h = src_dump.size
    px = src_dump.load()
    xs, ys = [], []
    for y in range(h):
        for x in range(w):
            r, g, b, _ = px[x, y]
            if r < 40 and g < 40 and b < 45:
                xs.append(x)
                ys.append(y)
    box = (min(xs), min(ys), max(xs) + 1, max(ys) + 1)
    panel = src_dump.crop(box)
    # Build a crisp 8px rounded-rectangle mask matching render.rs corner geometry.
    mask = Image.new('L', panel.size, 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, panel.width - 1, panel.height - 1), radius=8, fill=255)
    panel.putalpha(mask)

    # Prepare 1600x1000 16:10 backdrop cropped cleanly from client/site/assets/redline.webp
    # so it sits flush beside 16:10 Console stills in the README.
    canvas_w, canvas_h = 1600, 1000
    bg = Image.open(backdrop_path).convert('RGBA')
    scale = max(canvas_w / bg.width, canvas_h / bg.height)
    bg_resized = bg.resize((round(bg.width * scale), round(bg.height * scale)), Image.LANCZOS)
    left = (bg_resized.width - canvas_w) // 2
    top = round((bg_resized.height - canvas_h) * 0.42)
    canvas = bg_resized.crop((left, top, left + canvas_w, top + canvas_h))
    # Subtle cinematic vignette so the centered Couch Menu pops with crisp contrast.
    dim = Image.new('RGBA', canvas.size, (8, 10, 16, 62))
    canvas = Image.alpha_composite(canvas, dim)

    # Scale panel gently so every pixel-aligned glyph stays super legible at README display widths.
    panel_w = round(panel.width * 1.18)
    panel_h = round(panel.height * 1.18)
    panel_scaled = panel.resize((panel_w, panel_h), Image.LANCZOS)

    # Soft drop shadow under the rounded panel.
    shadow = Image.new('RGBA', canvas.size, (0, 0, 0, 0))
    px_x = (canvas_w - panel_w) // 2
    px_y = (canvas_h - panel_h) // 2
    ImageDraw.Draw(shadow).rounded_rectangle(
        (px_x, px_y + 10, px_x + panel_w, px_y + panel_h + 10), radius=10, fill=(0, 0, 0, 175)
    )
    shadow = shadow.filter(ImageFilter.GaussianBlur(radius=22))
    canvas = Image.alpha_composite(canvas, shadow)
    canvas.paste(panel_scaled, (px_x, px_y), panel_scaled)

    target = HOST_OUT / 'couch-menu.webp'
    canvas.convert('RGB').save(target, 'WEBP', quality=91, method=6)
    print(f'{target.relative_to(REPO)}  {canvas_w}x{canvas_h}  {target.stat().st_size // 1024} KB')


def mcp_demo(captures):
    """Encodes the Rubylight Host Console Workstation + MCP Computer Use lifecycle demo."""
    demo_txt = captures / 'console/mcp-demo/frames.txt'
    if demo_txt.exists():
        encode_screencast(
            demo_txt,
            HOST_OUT / 'mcp-workstation-demo.mp4',
            HOST_OUT / 'mcp-workstation-demo.webp',
            webp_width=1000,
            webp_fps=10,
            webp_quality=64,
        )


def nightjar(captures):
    for name, source in NIGHTJAR_STILLS.items():
        still(captures / source, NIGHTJAR_OUT / f'{name}.webp')

    inputs, filters = [], []
    previous = 'v0'
    for i, name in enumerate(NIGHTJAR_FILM):
        inputs += ['-loop', '1', '-framerate', '24', '-t', str(HOLD), '-i', captures / NIGHTJAR_STILLS[name]]
        filters.append(f'[{i}:v]scale=1440:900:force_original_aspect_ratio=decrease:flags=lanczos,'
                       f'pad=1440:900:(ow-iw)/2:(oh-ih)/2:color=0x090a0d,setsar=1,format=yuv420p[v{i}]')
        if i:
            offset = i * (HOLD - CROSSFADE)
            filters.append(f'[{previous}][v{i}]xfade=transition=fade:duration={CROSSFADE}:offset={offset:.3f}[x{i}]')
            previous = f'x{i}'
    film = NIGHTJAR_OUT / 'nightjar-tour.mp4'
    ffmpeg(*inputs, '-filter_complex_threads', 3, '-filter_complex', ';'.join(filters), '-map', f'[{previous}]',
           '-pix_fmt', 'yuv420p', '-c:v', 'libx264', '-preset', 'slow', '-crf', 17, '-movflags', '+faststart', '-an', film)
    print(f'{film.relative_to(REPO)}  {film.stat().st_size // 1024} KB  {duration(film):.1f} s')
    animated(film, NIGHTJAR_OUT / 'nightjar-tour.webp', 1000, 10, 68)


def mcp(captures):
    """Encodes the flagship MCP Remote Computer Use stills, MP4, and dark/light animated WebPs."""
    for name in ('mcp-settings', 'mcp-active'):
        for theme, border in CONSOLE_BORDERS.items():
            still(captures / f'console/stills/{name}-{theme}.png', HOST_OUT / f'console-{name}-{theme}.webp',
                  border=border)

    for theme in ('dark', 'light'):
        for state in ('active', 'paused'):
            still(captures / f'desktop/desktop-mcp-{state}-{theme}.png',
                  NIGHTJAR_OUT / f'desktop-mcp-{state}-{theme}.webp', width=1280)
            still(captures / f'android/work/android-mcp-{state}-{theme}.png',
                  NIGHTJAR_OUT / f'android-mcp-{state}-{theme}.webp', width=1600)

    film_dark = NIGHTJAR_OUT / 'mcp-takeover.mp4'
    ffmpeg('-f', 'concat', '-safe', 0, '-i', captures / 'desktop/mcp-seq/dark/frames.txt',
           '-vf', 'fps=30,format=yuv420p', '-c:v', 'libx264', '-preset', 'slow', '-crf', 18,
           '-movflags', '+faststart', '-an', film_dark)
    print(f'{film_dark.relative_to(REPO)}  {film_dark.stat().st_size // 1024} KB  {duration(film_dark):.1f} s')
    animated(film_dark, NIGHTJAR_OUT / 'mcp-takeover.webp', 960, 12, 62)

    film_light_tmp = captures / 'desktop/mcp-takeover-light.mp4'
    ffmpeg('-f', 'concat', '-safe', 0, '-i', captures / 'desktop/mcp-seq/light/frames.txt',
           '-vf', 'fps=30,format=yuv420p', '-c:v', 'libx264', '-preset', 'slow', '-crf', 18,
           '-movflags', '+faststart', '-an', film_light_tmp)
    animated(film_light_tmp, NIGHTJAR_OUT / 'mcp-takeover-light.webp', 960, 12, 62)


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    captures = Path(sys.argv[1])
    parts = sys.argv[2:] or ['console', 'browser', 'couch', 'mcp-demo']
    if 'console' in parts:
        console(captures)
    if 'browser' in parts:
        browser(captures)
    if 'couch' in parts:
        couch(captures)
    if 'mcp-demo' in parts:
        mcp_demo(captures)
    if 'nightjar' in parts:
        nightjar(captures)
    if 'mcp' in parts:
        mcp(captures)


if __name__ == '__main__':
    main()
