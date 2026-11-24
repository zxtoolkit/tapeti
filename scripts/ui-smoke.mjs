// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

// Headless UI smoke test. Start `npm run dev` first, then `npm run smoke`.
// Loads two of the test tapes (scripts/make-samples.mjs; the dev server serves core/tests/samples/ at /samples/), exercises the list, editor, data window, menus and undo,
// fails on console errors, and writes screenshots to web/scratch/.
import fs from 'node:fs';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';

// puppeteer-core is installed with the web app's dependencies, in web/node_modules.
const fromWeb = createRequire(import.meta.resolve('../web/package.json'));
const { default: puppeteer } = await import(pathToFileURL(fromWeb.resolve('puppeteer-core')).href);

const CHROME = process.env.CHROME ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const URL = process.env.SMOKE_URL ?? "http://localhost:5173/?open=samples/Tapeti%20demo.tzx&right=samples/Tapeti%20demo%20(variant).tzx";
const OUT = 'web/scratch';
fs.mkdirSync(OUT, { recursive: true });

const browser = await puppeteer.launch({ executablePath: CHROME, headless: true, args: ['--no-sandbox'] });
const page = await browser.newPage();
await page.setViewport({ width: 1280, height: 860 });
const errors = [];
page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
page.on('pageerror', (e) => errors.push('pageerror: ' + e.message));
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const rows = (pane) => page.$$eval(`.pane:${pane} .blocklist .row`, (r) => r.length);
const expect = (cond, msg) => { if (!cond) { errors.push('ASSERT: ' + msg); console.log('FAIL', msg); } else console.log('ok  ', msg); };
const clickMenu = async (menu, label) => {
  let title;
  for (const t of await page.$$('.menubar .menu .title')) if ((await t.evaluate((e) => e.textContent)).trim() === menu) title = t;
  if (!title) throw new Error('menu not found: ' + menu);
  await title.click();
  await wait(120);
  for (const it of await page.$$('.menu .dropdown .item')) {
    const t = (await it.evaluate((e) => e.textContent)).trim();
    if (t.startsWith(label)) { await it.click(); await wait(200); return; }
  }
  throw new Error('menu item not found: ' + label);
};

await page.goto(URL, { waitUntil: 'networkidle0' });
await page.waitForSelector('.blocklist .row');
await wait(300);
await page.evaluate(() => { document.documentElement.dataset.theme = 'light'; });
expect((await rows('first-child')) === 19, 'left tape has 19 blocks');
expect((await rows('last-child')) === 10, 'right tape has 10 blocks');
await page.screenshot({ path: `${OUT}/01-main.png` });

// a CSW block's bytes are pulse lengths: no flag byte, no checksum to fail
const right = await page.$$('.pane:last-child .blocklist .row');
await right[8].click();
await wait(150);
const cswInfo = await page.$eval('.pane:last-child .editor .infocol', (e) => e.textContent);
expect(cswInfo.includes('Data length') && !cswInfo.includes('Flag byte') && !cswInfo.includes('Checksum byte'), 'a CSW block shows no flag or checksum');

// nor does a direct recording, though its samples start with 0xFF
await right[7].click();
await wait(150);
await page.keyboard.press('Enter');
await page.waitForSelector('.datawin');
const hideChecks = await page.$$eval('.datawin label', (ls) => ls.filter((l) => /^Hide (flag|checksum) byte$/.test(l.textContent.trim())).map((l) => { const i = l.querySelector('input'); return i.checked || !i.disabled; }));
expect(hideChecks.length === 2 && !hideChecks.some(Boolean), "a direct recording's data window has no flag or checksum to hide");
await page.keyboard.press('Escape');
await wait(150);

await right[6].click();
await wait(150);
expect((await page.$eval('.pane:last-child .row.cursor .kind', (e) => e.textContent)) === 'SCREEN?', 'screen block detected');
await page.keyboard.press('Enter');
await page.waitForSelector('.datawin');
await wait(300);
expect((await page.$eval('.datawin .tab.active', (e) => e.textContent)) === 'Screen', 'data window opens on Screen tab');
await page.screenshot({ path: `${OUT}/02-datawindow-screen.png` });

// Reverse order moves the base to the end of screen memory; unticking it must
// move the base back, or the picture sits above the screen and the view is blank
const check = async (label) => page.evaluateHandle((l) => [...document.querySelectorAll('.datawin label')].find((x) => x.textContent.trim() === l).querySelector('input'), label);
const screenNote = () => page.$eval('.datawin .screenwrap .note', (e) => e.textContent.trim());
const wholePicture = await screenNote();
const rev = await check('Reverse order (DEC IX)');
await rev.click(); await wait(200);
expect((await screenNote()) === wholePicture, 'reversed, the picture is still on the screen');
await rev.click(); await wait(200);
expect((await screenNote()) === wholePicture, 'unticking Reverse order brings the picture back');

await page.click('.datawin .tab[data-view=dump]');
await wait(150);

// the Dec/Hex switch belongs to the screen it is on
const mainBase = () => page.$eval('.statusbar .cell', (e) => e.textContent.trim());
const winBase = () => page.$eval('.datawin .basecell', (e) => e.textContent.trim());
expect((await winBase()) === 'Dec', 'the data window opens on Dec');
await page.click('.datawin .basecell');
await wait(150);
expect((await winBase()) === 'Hex', 'its own switch turns it to Hex');
expect((await mainBase()) === 'Dec', 'and the main window stays on Dec');
await page.keyboard.press('Escape');
await wait(150);
expect(!(await page.$('.datawin')), 'Escape closes the data window');

const leftH = await page.$$('.pane:first-child .blocklist .row');
await leftH[1].click();
await page.keyboard.press('Enter');
await page.waitForSelector('.datawin');
await wait(250);
expect((await page.$eval('.datawin .tab.active', (e) => e.textContent)) === 'Header', 'header block opens on the Header tab');
await page.screenshot({ path: `${OUT}/05-datawindow-header.png` });
const hdrName = () => page.$eval('.datawin .hdrview .row .v input[type=text]', (e) => e.value.trim());
expect((await hdrName()).startsWith('demo'), 'the header view names the file');
// the same fields the block editor has, and they edit here too
await page.click('.datawin .hdrview .row .v input[type=text]');
await page.keyboard.press('End');
for (let i = 0; i < 10; i++) await page.keyboard.press('Backspace');
await page.keyboard.type('renamed');
await wait(150);
expect((await hdrName()) === 'renamed', 'the header view edits the name');
await page.click('.datawin .mfooter button.primary');
await wait(200);
const editorName = () => page.evaluate(() => { const l = [...document.querySelectorAll('.pane:first-child .editor .grid label')].find((x) => x.textContent.trim() === 'Name'); return l && l.nextElementSibling ? l.nextElementSibling.value : null; });
expect((await editorName()) === 'renamed', 'committing writes the header back into the block');
await page.keyboard.down('Meta'); await page.keyboard.press('z'); await page.keyboard.up('Meta');
await wait(150);
expect((await editorName()).startsWith('demo'), 'and undo puts the old name back');
await page.keyboard.press('Enter');
await page.waitForSelector('.datawin');
await wait(250);
await page.keyboard.press('Escape');
await wait(150);

// the menu bar is grouped by subject, not by pane; what is per pane hangs off the pane's header
const menuTitles = await page.$$eval('.menubar .menu .title', (t) => t.map((e) => e.textContent.trim()));
expect(menuTitles.join(' ') === 'File Edit Block Tape Play View Help', 'the menu bar reads File Edit Block Tape Play View Help');
await page.click('.pane:last-child .toolbar button[title="More for this tape"]');
await wait(150);
expect((await page.$$('.pane:last-child .pane-more .dropdown .item')).length === 8, "the pane header's overflow menu opens");
await page.screenshot({ path: `${OUT}/06-pane-menu.png` });
await page.click('.pane:last-child .toolbar button[title="More for this tape"]');
await wait(150);
expect((await page.$$('.pane-more .dropdown')).length === 0, 'and closes again');
const ctxRow = (await page.$$('.pane:first-child .blocklist .row'))[3];
await ctxRow.click({ button: 'right' });
await wait(150);
expect((await page.$$('.ctxmenu .item')).length === 13, 'the right-click menu is the short list');
await page.screenshot({ path: `${OUT}/07-context-menu.png` });
await page.keyboard.press('Escape');
await page.mouse.click(5, 5);
await wait(150);

const left = await page.$$('.pane:first-child .blocklist .row');
await left[3].click();
await clickMenu('Edit', 'Delete');
expect((await rows('first-child')) === 18, 'menu Delete removes a block');
await clickMenu('Edit', 'Undo');
expect((await rows('first-child')) === 19, 'menu Undo restores it');

// hex edit + commit + undo (block 2 is BASIC)
const left2 = await page.$$('.pane:first-child .blocklist .row');
await left2[2].click();
await page.keyboard.press('Enter');
await page.waitForSelector('.datawin');
expect((await page.$eval('.datawin .tab.active', (e) => e.textContent)) === 'BASIC', 'BASIC block opens on BASIC tab');

// editing the program as text
const button = async (label) => page.evaluateHandle((l) => [...document.querySelectorAll('.datawin button')].find((x) => x.textContent.trim() === l), label);
await (await button('Edit')).click();
await page.waitForSelector('.datawin .basic-source');
await wait(200);
const syntax = await check('Check syntax');
expect(await syntax.evaluate((e) => e.checked), 'the BASIC editor checks the syntax unless told not to');
await page.screenshot({ path: `${OUT}/08-datawindow-basic-edit.png` });
await page.click('.datawin .basic-source');
await page.keyboard.down('Meta'); await page.keyboard.press('ArrowDown'); await page.keyboard.up('Meta');
await page.keyboard.type('\n9000 LET a$=1');
await (await button('Apply')).click();
await wait(200);
const firstError = () => page.$eval('.datawin .basic-errors .error', (e) => e.textContent.trim());
expect((await firstError()).includes('string variable takes a string'), 'a line the ROM would not take is reported');
await page.screenshot({ path: `${OUT}/09-datawindow-basic-error.png` });
await syntax.click();
await wait(150);
await (await button('Apply')).click();
await wait(200);
expect(!(await page.$('.datawin .basic-source')), 'unticked, the same line is only spelling and goes in');
await page.keyboard.down('Meta'); await page.keyboard.press('z'); await page.keyboard.up('Meta');
await wait(150);

await page.click('.datawin .tab[data-view=dump]');
await wait(150);
// a standard block hides its flag and checksum by default; the dump is editable
// anyway, and the byte typed lands where the view shows it
const cell = (n) => page.$$eval('.datawin .dump .hexb', (e, i) => e[i].textContent, n);
await (await page.$('.datawin .dump .hexb')).click();
await page.keyboard.type('2a');
await wait(150);
expect((await cell(0)) === '2A', 'typing edits a byte while the flag and checksum are hidden');
for (const label of ['Hide flag byte', 'Hide checksum byte']) {
  const el = await page.evaluateHandle((l) => [...document.querySelectorAll('.datawin label')].find((x) => x.textContent.trim() === l).querySelector('input'), label);
  if (await el.evaluate((e) => e.checked)) await el.click();
}
await wait(150);
expect((await cell(0)) === 'FF' && (await cell(1)) === '2A', 'that byte was the first body byte, not the flag');
await (await page.$('.datawin .dump .hexb')).click();
await page.keyboard.type('41');
await wait(150);
expect((await page.$eval('.datawin .dump .hexb', (e) => e.textContent)) === '41', 'typing hex edits the byte');
await page.click('.datawin .mfooter button.primary');
await wait(200);
expect((await page.$eval('.pane:first-child .fname', (e) => e.textContent)) !== '' && !!(await page.$('.pane:first-child .dirty-dot')), 'commit marks the tape dirty');
await page.keyboard.down('Meta'); await page.keyboard.press('z'); await page.keyboard.up('Meta');
await wait(150);
expect((await page.$eval('.pane:first-child .editor .infocol', (e) => e.textContent)).includes('Flag byte 255'), 'undo restores the original flag byte');

// program picker selects the whole program; extract copies it to the other pane
await page.click('.pane:first-child .toolbar button[title="Programs…"]');
await page.waitForSelector('.modal.programs');
expect((await page.$$('.modal.programs .proglist .t')).length === 1, 'demo tape shows one program');
expect((await page.$eval('.modal.programs .proglist .t .name', (e) => e.textContent)).startsWith('demo'), 'program is named after its BASIC header');
await page.click('.modal.programs .mfooter button.primary');
await wait(150);
expect((await page.$$('.pane:first-child .row.selected')).length === 19, 'picking the program selects all its blocks');
await clickMenu('Block', 'Extract to other pane');
await wait(200);
expect((await rows('last-child')) === 19, 'extract copies the selection into the right pane');
expect((await page.$eval('.pane:last-child .fname', (e) => e.textContent)) === 'demo.tzx', 'the extracted tape is named after the program');
expect((await rows('first-child')) === 19, 'the source tape is untouched');
await page.screenshot({ path: `${OUT}/04-extract.png` });

// deleting the last block leaves a new tape, not a named one with nothing on it
const rightRows = await page.$$('.pane:last-child .blocklist .row');
await rightRows[0].click();
await page.keyboard.down('Shift');
await (await page.$$('.pane:last-child .blocklist .row')).at(-1).click();
await page.keyboard.up('Shift');
await page.keyboard.press('Delete');
await wait(200);
expect((await rows('last-child')) === 0, 'the whole tape is deleted');
expect((await page.$eval('.pane:last-child .fname', (e) => e.textContent)) === 'new', 'an emptied pane is a new tape');
expect(!(await page.$('.pane:last-child .dirty-dot')), 'with nothing to save');
await page.keyboard.down('Meta'); await page.keyboard.press('z'); await page.keyboard.up('Meta');
await wait(200);
expect((await rows('last-child')) === 19 && (await page.$eval('.pane:last-child .fname', (e) => e.textContent)) === 'demo.tzx', 'undo brings the tape and its name back');

await page.evaluate(() => { document.documentElement.dataset.theme = 'dark'; });
await wait(150);
await page.screenshot({ path: `${OUT}/03-dark.png` });

// ?theme= pins the theme for a page that embeds the app: no switch of the app's own, nothing remembered
expect(!!(await page.$('.menubar > button')), 'the menu bar has a theme switch');
await page.evaluate(() => localStorage.setItem('tapeti.theme', 'light'));
const pinned = new globalThis.URL(URL);
pinned.searchParams.set('theme', 'dark');
// a page of its own: the tapes above were edited, and leaving would ask about unsaved changes
const embed = await browser.newPage();
embed.on('pageerror', (e) => errors.push('pageerror: ' + e.message));
await embed.goto(pinned.href, { waitUntil: 'networkidle0' });
await embed.waitForSelector('.menubar');
const root = await embed.evaluate(() => ({ ...document.documentElement.dataset }));
expect(root.theme === 'dark' && root.themePinned === 'dark', '?theme=dark wins over the remembered light');
expect(!(await embed.$('.menubar > button')), 'a pinned theme has no menu bar switch');
for (const t of await embed.$$('.menubar .menu .title')) if ((await t.evaluate((e) => e.textContent)).trim() === 'View') await t.click();
await wait(120);
const viewItems = await embed.$$eval('.menu .dropdown .item', (its) => its.map((e) => e.textContent));
expect(viewItems.length > 0 && !viewItems.some((t) => t.startsWith('Theme')), 'nor Theme items in the View menu');
expect((await embed.$$eval('.menu .dropdown > *', (els) => els.filter((e, i) => e.classList.contains('sep') && els[i - 1]?.classList.contains('sep')).length)) === 0, 'and no doubled separator where they were');
expect((await embed.evaluate(() => localStorage.getItem('tapeti.theme'))) === 'light', 'the remembered choice is left alone');


// A recording dropped on a pane: the dialog, then the Worker's decode lands as the pane's tape.
// The WAV is made here: one ROM data block on a signal centred on zero, as a tape is, ended by
// the saver's closing level.
const rec = await browser.newPage();
await rec.setViewport({ width: 1280, height: 860 });
rec.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
rec.on('pageerror', (e) => errors.push('pageerror: ' + e.message));
await rec.goto(new globalThis.URL('/', URL).href, { waitUntil: 'networkidle0' });
await rec.waitForSelector('.pane');
await rec.evaluate(() => {
  const rate = 44100, t = rate / 3500000, out = [];
  const data = [0xff, 1, 2, 3, 4, 5];
  data.push(data.reduce((x, d) => x ^ d, 0));
  let high = false;
  const half = (ts) => { const n = Math.round(ts * t); for (let i = 0; i < n; i++) out.push(high ? 0.5 : -0.5); high = !high; };
  for (let i = 0; i < rate / 2; i++) out.push(0);
  for (let i = 0; i < 3223; i++) half(2168);
  half(667); half(735);
  for (const b of data) for (let k = 7; k >= 0; k--) { const ts = (b >> k) & 1 ? 1710 : 855; half(ts); half(ts); }
  // The saver's closing level: the edge that ends the last bit.
  half(945);
  for (let i = 0; i < rate; i++) out.push(0);
  const wav = new DataView(new ArrayBuffer(44 + out.length * 2));
  const tag = (o, s) => [...s].forEach((c, i) => wav.setUint8(o + i, c.charCodeAt(0)));
  tag(0, 'RIFF'); wav.setUint32(4, 36 + out.length * 2, true); tag(8, 'WAVEfmt ');
  wav.setUint32(16, 16, true); wav.setUint16(20, 1, true); wav.setUint16(22, 1, true);
  wav.setUint32(24, rate, true); wav.setUint32(28, rate * 2, true); wav.setUint16(32, 2, true); wav.setUint16(34, 16, true);
  tag(36, 'data'); wav.setUint32(40, out.length * 2, true);
  out.forEach((v, i) => wav.setInt16(44 + i * 2, Math.round(v * 32767), true));
  const dt = new DataTransfer();
  dt.items.add(new File([wav.buffer], 'side-a.wav'));
  document.querySelector('.pane:last-child .blocklist').dispatchEvent(new DragEvent('drop', { dataTransfer: dt, bubbles: true, cancelable: true }));
});
await rec.waitForSelector('.modal.recording', { timeout: 5000 });
const recText = await rec.$eval('.modal.recording', (e) => e.textContent);
expect(recText.includes('Blocks, decoded'), 'a dropped recording asks how to take it in');
expect(recText.includes('Loaders recognised on the tape'), 'and which loader to read it with');
await rec.screenshot({ path: `${OUT}/20-recording-dialog.png` });
await rec.click('.modal.recording button.primary');
await rec.waitForFunction(() => document.querySelectorAll('.pane:last-child .blocklist .row').length > 0 || document.querySelector('.modal'), { timeout: 10000 });
const recMessage = await rec.evaluate(() => document.querySelector('.modal')?.textContent);
expect(!recMessage, recMessage ? `no message instead: ${recMessage}` : 'with no message in between');
const recRows = await rec.$$eval('.pane:last-child .blocklist .row', (r) => r.map((e) => e.textContent));
expect(recRows.length === 1 && recRows[0].includes('Standard'), 'the worker decoded it into its one standard block');
expect((await rec.$eval('.statusbar', (e) => e.textContent)).includes('Decoded side-a.wav: 1 block'), 'and the status bar says so');
await rec.screenshot({ path: `${OUT}/21-recording-decoded.png` });

await browser.close();
if (errors.length) {
  console.error('\nErrors:\n' + errors.join('\n'));
  process.exit(1);
}
console.log('\nSmoke test passed. Screenshots in ' + OUT + '/');
