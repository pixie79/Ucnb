// Browser smoke test. Start ucnb in local mode with read_only = false, then:
//   UCNB_URL='http://127.0.0.1:PORT/#token=...' node tests/e2e.mjs
import assert from 'node:assert/strict';
import { chromium } from 'playwright';

const url = process.env.UCNB_URL;
assert.ok(url, 'set UCNB_URL to the link ucnb printed');
const shots = process.env.UCNB_SHOTS;
const browser = await chromium.launch({ executablePath: process.env.CHROME || undefined });
const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
const problems = [];
page.on('pageerror', (e) => problems.push(`pageerror: ${e.message}`));
page.on('console', (m) => { if (m.type() === 'error') problems.push(`console: ${m.text()}`); });
const shot = async (name) => { if (shots) await page.screenshot({ path: `${shots}/${name}.png`, fullPage: true }); };

await page.goto(url);
await page.getByText('Local DuckDB').waitFor();
assert.ok(!page.url().includes('token'), 'the token is stripped from the address bar');

// Power user: a multi-statement SQL cell, run from the keyboard.
await page.getByRole('button', { name: 'SQL', exact: true }).click();
await page.keyboard.type(
  "CREATE OR REPLACE TABLE bets AS SELECT * FROM (VALUES ('football', DATE '2026-12-01', 120.50), " +
  "('football', DATE '2026-12-02', 80), ('tennis', DATE '2026-12-01', 40), ('golf', DATE '2026-12-02', 15)) " +
  'v(sport, day, stake); SELECT * FROM bets ORDER BY stake DESC;');
await page.keyboard.press('Control+Enter');
await page.getByText('4 rows').waitFor();
assert.equal(await page.locator('.cell tbody tr').count(), 4);
assert.equal(await page.locator('.cell tbody tr').first().locator('td').first().textContent(), 'football');

// End user: drag a table into a Build cell, group and measure with buttons.
await page.getByRole('button', { name: 'Build (drag and drop)' }).click();
const tree = page.locator('#tree');
await tree.getByText('memory', { exact: true }).click();
await tree.getByText('main', { exact: true }).click();
const build = page.locator('.cell').nth(1);
await tree.locator('summary', { hasText: 'bets' }).dragTo(build);
await build.getByText('"memory"."main"."bets"').waitFor();
await build.getByRole('button', { name: 'Group by sport' }).click();
// A numeric column dragged in becomes a Sum measure.
await tree.locator('summary', { hasText: 'bets' }).click();
await tree.locator('.col', { hasText: 'stake' }).dragTo(build);
await build.locator('.chip', { hasText: 'stake' }).waitFor();
await build.getByRole('button', { name: '▶ Run' }).click();
await build.getByText('3 rows').waitFor();
const first = await build.locator('tbody tr').first().locator('td').allTextContents();
assert.deepEqual(first, ['football', '200.50']);
await build.getByText('SQL this builds').click();
assert.match(await build.locator('details pre').textContent(), /sum\("stake"\) AS "sum_stake"/);

// Chart it.
await build.getByRole('button', { name: 'Chart' }).click();
await build.locator('.chart canvas').waitFor();
assert.equal(await build.getByLabel('Horizontal axis').inputValue(), 'sport');
await build.getByLabel('Chart type').selectOption('line');
await build.locator('.chart canvas').waitFor();
await shot('build-chart');

// Build cells are read-only even though this server allows writes.
await page.getByRole('button', { name: 'Ask (plain English)' }).click();
const ask = page.locator('.cell').nth(2);
await ask.getByText('Ask needs a workspace connection').waitFor();
assert.ok(await ask.getByRole('button', { name: 'Write SQL' }).isDisabled());

// A long query can be stopped, and the cell works again afterwards.
await page.getByRole('button', { name: 'SQL', exact: true }).last().click();
const slow = page.locator('.cell').nth(3);
await page.keyboard.type('SELECT count(*) FROM range(100000000000) a, range(1000) b');
await page.keyboard.press('Control+Enter');
await slow.getByText('Running…').waitFor();
await page.waitForTimeout(300);
await slow.getByRole('button', { name: '■ Stop' }).click();
await slow.getByText('Query cancelled.').waitFor();
await slow.getByRole('button', { name: '▶ Run' }).waitFor();

// Exact types survive the trip: a decimal, a date and a 64-bit integer.
await page.getByRole('button', { name: 'SQL', exact: true }).last().click();
const exact = page.locator('.cell').nth(4);
await page.keyboard.type("SELECT 0.10::DECIMAL(9,2) AS m, DATE '2026-12-25' AS d, 9007199254740993 AS big, NULL AS n");
await page.keyboard.press('Control+Enter');
await exact.getByText('1 row').waitFor();
assert.deepEqual(await exact.locator('tbody td').allTextContents(), ['0.10', '2026-12-25', '9007199254740993', 'null']);

// Read errors are shown, not swallowed.
await page.getByRole('button', { name: 'SQL', exact: true }).last().click();
await page.keyboard.type('SELEC oops');
await page.keyboard.press('Control+Enter');
await page.locator('.cell').nth(5).getByRole('alert').waitFor();

// Save, start again, reopen: cells, build settings and the chart come back.
await page.locator('#nb-name').fill('smoke');
await page.getByRole('button', { name: 'Save', exact: true }).click();
await page.getByText('Saved smoke.ipynb').waitFor();
page.on('dialog', (d) => d.accept());
await page.getByRole('button', { name: 'New', exact: true }).click();
assert.equal(await page.locator('.cell').count(), 0);
await page.getByRole('button', { name: 'Open', exact: true }).click();
await page.getByRole('button', { name: 'smoke.ipynb' }).click();
await page.locator('.cell').nth(5).waitFor();
assert.equal(await page.locator('.cell').count(), 6);
const reopened = page.locator('.cell').nth(1);
await reopened.locator('.chip', { hasText: 'sport' }).waitFor();
await reopened.getByRole('button', { name: '▶ Run' }).click();
await reopened.locator('.chart canvas').waitFor();
assert.equal(await reopened.getByLabel('Chart type').inputValue(), 'line');
await shot('reopened');

// A hostile notebook cannot inject markup.
await page.evaluate(() => { window.__xss = 0; });
const evil = { nbformat: 4, nbformat_minor: 5, metadata: {}, cells: [
  { cell_type: 'markdown', metadata: {}, source: '<img src=x onerror="window.__xss=1"><script>window.__xss=1</script>' },
  { cell_type: 'code', metadata: { ucnb: { mode: 'build', build: { table: { catalog: '<img src=x onerror="window.__xss=1">', schema: 's', table: 't' } } } }, outputs: [], execution_count: null, source: '%sql\nSELECT \'<img src=x onerror="window.__xss=1">\' AS "<b>h</b>"' },
] };
await page.locator('#file').setInputFiles({ name: 'evil.ipynb', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify(evil)) });
await page.locator('.cell .chip', { hasText: 'onerror' }).waitFor();
await page.locator('.cell').nth(1).getByRole('button', { name: 'SQL', exact: true }).click();
await page.locator('.cell').nth(1).getByRole('button', { name: '▶ Run' }).click();
await page.locator('.cell').nth(1).getByText('1 row').waitFor();
await page.waitForTimeout(300);
assert.equal(await page.evaluate(() => window.__xss), 0, 'no script from the notebook ran');
assert.equal(await page.locator('#cells img').count(), 0);

// A Rust function compiled into ucnb, inserted from the Data panel and run.
await page.getByRole('button', { name: 'SQL', exact: true }).last().click();
const udf = page.locator('.cell').last();
await page.keyboard.type('SELECT ');
await page.getByRole('button', { name: 'Insert odds_to_decimal into the selected SQL cell' }).click();
await page.keyboard.type("'5/2') AS d");
await page.keyboard.press('Control+Enter');
await udf.getByText('1 row').waitFor();
assert.deepEqual(await udf.locator('tbody td').allTextContents(), ['3.5']);

// Autocomplete: what follows a dot comes from the catalog, and an alias leads to its columns.
await page.getByRole('button', { name: 'SQL', exact: true }).last().click();
const typed = page.locator('.cell').last();
await page.keyboard.type('SELECT * FROM memory.main.be');
await page.locator('.CodeMirror-hint', { hasText: 'bets' }).waitFor();
await page.keyboard.press('Enter');
await page.keyboard.type(' b WHERE b.st');
await page.locator('.CodeMirror-hint', { hasText: 'stake' }).waitFor();
await page.keyboard.press('Enter');
await page.keyboard.type(' > 20 ORDER BY b.stake');
await page.keyboard.press('Control+Enter');
await typed.getByText('3 rows').waitFor();
assert.equal(await page.locator('.CodeMirror-hints').count(), 0, 'running closes the list');

// Statistics of the result on the page, and of a whole table from the Data panel.
await typed.getByRole('button', { name: 'Statistics' }).click();
assert.deepEqual(await typed.locator('tbody tr').nth(2).locator('td').allTextContents(),
  ['stake', 'Decimal(12, 2)', '3', '0', '3', '40.00', '120.50', '80.1667']);
await typed.getByRole('button', { name: 'Table', exact: true }).click();
await page.getByRole('button', { name: 'Column statistics for bets' }).click();
await page.locator('dialog td', { hasText: 'DECIMAL' }).waitFor();
assert.equal(await page.locator('dialog tbody tr').count(), 3);
await page.getByRole('button', { name: 'Close' }).click();

// Text cells show Markdown, built without markup.
await page.getByRole('button', { name: 'Text', exact: true }).click();
await page.keyboard.type('# Stakes\n\nThe **big** ones. <img src=x onerror="window.__xss=1">\n\n- [docs](https://example.com)\n- [bad](javascript:window.__xss=1)');
await page.keyboard.press('Control+Enter');
const note = page.locator('.cell').last();
assert.equal(await note.locator('.md h2').textContent(), 'Stakes');
assert.equal(await note.locator('.md strong').textContent(), 'big');
assert.equal(await note.locator('.md a').count(), 1);
assert.equal(await note.locator('.md img').count(), 0);
await note.getByRole('button', { name: 'Edit' }).click();
assert.match(await note.locator('textarea').inputValue(), /^# Stakes/);
await note.getByRole('button', { name: 'Done' }).click();

// Results are kept in the file only when asked, and come back without a run.
await page.locator('#nb-name').fill('plain');
await page.getByRole('button', { name: 'Save', exact: true }).click();
await page.getByText('Saved plain.ipynb').waitFor();
await page.getByLabel('Keep results in the file').check();
await page.locator('#nb-name').fill('kept');
await page.getByRole('button', { name: 'Save', exact: true }).click();
await page.getByText('Saved kept.ipynb').waitFor();
const saved = async (name) => JSON.stringify(await (await fetch(new URL(`/api/notebooks/${name}.ipynb`, url), { headers: { Authorization: `Bearer ${new URL(url).hash.split('=')[1]}` } })).json());
assert.doesNotMatch(await saved('plain'), /120\.50/);
assert.match(await saved('kept'), /120\.50/);
await page.getByRole('button', { name: 'New', exact: true }).click();
assert.equal(await page.getByLabel('Keep results in the file').isChecked(), false);
await page.getByRole('button', { name: 'Open', exact: true }).click();
await page.getByRole('button', { name: 'kept.ipynb' }).click();
const back = page.locator('.cell', { hasText: 'Kept in the file: 3 rows' });
await back.waitFor();
assert.equal(await back.locator('tbody tr').first().locator('td').last().textContent(), '40.00');
assert.equal(await page.getByLabel('Keep results in the file').isChecked(), true);
await page.waitForTimeout(200);
assert.equal(await page.evaluate(() => window.__xss), 0, 'nothing from the text cell ran');
await shot('kept');

// Optional pieces of the UI must not leak as the text "undefined".
assert.doesNotMatch(await page.locator('header').innerText() + await page.locator('nav').innerText(), /\bundefined\b/);
await page.locator('#conn').click();
assert.doesNotMatch(await page.locator('dialog').innerText(), /\b(false|undefined)\b/);
await page.getByRole('button', { name: 'Close' }).click();
assert.deepEqual(problems.filter((p) => !p.includes('400 (Bad Request)')), []);
await browser.close();
console.log('e2e ok');
