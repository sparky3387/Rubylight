// Render the Nightjar homepage as a 1200 × 630 link preview, entirely from local assets.
// node scripts/demo/social-card.mjs [output.png]
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_MODULE || 'playwright-core');
const homepage = new URL('../../site/index.html', import.meta.url);
const output = process.argv[2] || fileURLToPath(new URL('assets/og.png', homepage));
const browser = await chromium.launch({
  ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE }
    : process.env.PLAYWRIGHT_BROWSERS_PATH ? {} : { channel: 'chrome' }),
  args: ['--force-color-profile=srgb'],
});
try {
  const page = await browser.newPage({
    viewport: { width: 1200, height: 630 },
    offline: true,
    colorScheme: 'dark',
    reducedMotion: 'reduce',
  });
  const errors = [];
  page.on('requestfailed', request => errors.push(request.url()));
  await page.goto(homepage.href);

  // The card needs a readable wordmark at thumbnail size and no clickable controls.
  await page.addStyleTag({ content: `
    .site-header, .actions, main > :not(.overview), .site-footer { display: none; }
    .introduction { min-height: 100vh; width: calc(100% - 132px); }
    .brand { gap: 16px; font-size: 44px; margin-bottom: 48px; }
    .brand img { width: 66px; height: 66px; }
    .overview h1 { font-size: 66px; }
    .overview .lead { font-size: 24px; max-width: 34ch; }
  ` });
  await page.evaluate(async () => {
    document.querySelector('.invitation').prepend(document.querySelector('.site-header .brand'));
    await document.fonts.ready;
    await Promise.all([...document.querySelectorAll('.introduction img')].map(img => img.decode()));
    for (const selector of ['.brand', 'h1', '.lead', '.handheld']) {
      const box = document.querySelector('.introduction ' + selector).getBoundingClientRect();
      if (!box.width || box.left < 0 || box.top < 0 || box.right > innerWidth || box.bottom > innerHeight) {
        throw new Error('Social card layout does not fit: ' + selector);
      }
    }
  });
  if (errors.length) throw new Error('Missing local assets: ' + errors.join(', '));
  await page.screenshot({ path: output, type: 'png' });
  console.log(output);
} finally {
  await browser.close();
}
