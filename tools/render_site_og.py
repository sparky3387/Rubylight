#!/usr/bin/env python3
"""Render Rubylight's social card and poster from the local landing page.

Run python3 tools/render_site_og.py [--check]. Requires Node and Playwright
in rust/web or PLAYWRIGHT_MODULE pointing to a local installation. Use
Playwright's Chromium or set CHROMIUM_EXECUTABLE. For byte comparisons use
the original rendering environment (Playwright 1.66.0, Chromium 160.0.8195.19
on Linux). The script needs no site build, server or network connection.

The product artwork uses an original, fictional racing game. Figtree is
copyright 2022 The Figtree Project Authors (SIL OFL 1.1, see NOTICE).
"""

from __future__ import annotations

import argparse
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
SITE = ROOT / "site"
OUTPUTS = ("og.png", "poster.jpg")

# Use the same Chromium rendering path as tools/site_review.mjs. Only the
# composition and the short caption differ from the homepage.
RENDER = r"""
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const { join } = require('node:path');
const { pathToFileURL } = require('node:url');
const directory = process.argv[2];

async function render() {
  const browser = await chromium.launch({executablePath: process.env.CHROMIUM_EXECUTABLE});
  try {
    const page = await browser.newPage({offline: true, colorScheme: 'dark', deviceScaleFactor: 1});
    const failed = [];
    page.on('requestfailed', request => failed.push(request.url()));
    await page.goto(pathToFileURL(join(directory, 'index.html')).href);
    await page.evaluate(() => {
      const pick = selector => {
        const element = document.querySelector(selector);
        if (!element) throw new Error('Missing landing page element: ' + selector);
        return element;
      };
      const caption = pick('.intro .lead');
      caption.textContent = 'A free, open-source Windows host for Nightjar and Moonlight.';
      const copy = document.createElement('section');
      copy.append(pick('.brand'), pick('.intro h1'), caption);
      document.body.replaceChildren(copy, pick('.devices'));
    });
    await page.addStyleTag({content: `
      body {
        background: var(--studio);
        width: 100vw;
        height: 100vh;
        display: grid;
        grid-template-columns: 1fr 1.07fr;
        align-items: center;
        padding: 0 5.5vw;
        gap: 4vw;
      }
      .brand { font-size: 3vw; gap: 1.2vw; text-decoration: none; }
      .brand img { width: 4vw; height: 4vw; }
      h1 {
        font-size: 5.85vw;
        line-height: 1.07;
        letter-spacing: -.04em;
        margin-block: 3.4vw 1.6vw;
        text-wrap: pretty;
      }
      .lead { font-size: 2.08vw; line-height: 1.36; max-width: 31ch; }
      .devices { width: 111%; max-width: none; }
    `});
    const [card, poster] = process.argv.slice(3);
    for (const [width, height, file] of [[1200, 630, card], [1280, 720, poster]]) {
      await page.setViewportSize({width, height});
      await page.evaluate(async () => {
        await document.fonts.ready;
        if (![...document.fonts].some(font => font.family === 'Figtree' && font.status === 'loaded'))
          throw new Error('The landing page did not load Figtree');
        await document.querySelector('.brand img').decode();
        await document.querySelector('.devices').decode();
        if (document.body.scrollWidth > innerWidth || document.body.scrollHeight > innerHeight)
          throw new Error('Social card content exceeds the viewport');
      });
      if (failed.length) throw new Error('Missing social card assets: ' + failed.join(', '));
      await page.screenshot({
        path: join(directory, file),
        quality: file.endsWith('.jpg') ? 94 : undefined,
      });
    }
  } finally {
    await browser.close();
  }
}

render().catch(error => { console.error(error); process.exitCode = 1; });
"""


def render(directory: Path) -> None:
    # Mirror the static assets used by site/build.py without requiring or
    # overwriting _site. No download links or release data appear on the card.
    for name in ("index.html", "style.css", "tokens.css", "favicon.svg", "redline.webp"):
        shutil.copyfile(SITE / name, directory / name)
    for font in (ROOT / "client/site/assets").glob("Figtree-*"):
        shutil.copyfile(font, directory / font.name)
    result = subprocess.run(
        ["node", "-", str(directory), *OUTPUTS], input=RENDER, text=True, cwd=ROOT / "rust/web"
    )
    if result.returncode:
        raise SystemExit(result.returncode)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="compare both files without writing")
    args = parser.parse_args()
    with TemporaryDirectory(prefix="rubylight-social-") as path:
        directory = Path(path)
        render(directory)
        stale = []
        for name in OUTPUTS:
            source, target = directory / name, SITE / name
            if target.is_file() and source.read_bytes() == target.read_bytes():
                print(f"site/{name} is current")
            elif args.check:
                stale.append(f"site/{name}")
            else:
                shutil.copyfile(source, target)
                print(f"Rendered site/{name}")
        if stale:
            raise SystemExit("Out of date: " + ", ".join(stale))


if __name__ == "__main__":
    main()
