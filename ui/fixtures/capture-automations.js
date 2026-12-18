// Screenshot matrix for every state of Build > Automations (see docs/ui.md, "Changing it").
// It answers the automation and record calls of the page itself, with made-up data, so nothing real is
// read or changed. Paste into the Playwright MCP tool `browser_run_code_unsafe` with any Basewright server
// running whose contract has the entities Mail, Customer, Contact and Deal, signed in once
// as an owner (OWNER / PASSWORD below).
// States: empty (no run failed), several (rules, some failed), after-again (Run again pressed on one),
// paused (a rule paused), error (an action refused, shown inside its card).
// Writes automations-<state>-<390|1280>-<light|dark>.png into OUT.
globalThis.captureAutomations = async (page) => {
  const OUT = ''; // set to a folder of your own for the screenshots (it must exist)
  if (!OUT) throw new Error('Set OUT to a folder for the screenshots first');
  const BASE = 'http://127.0.0.1:18471/';
  const OWNER = 'boss', PASSWORD = 'paste the password you gave `basewright user add`';
  const log = [];
  const wait = (ms) => page.waitForTimeout(ms || 500);
  page.on('dialog', d => { log.push('native ' + d.type() + ': ' + d.message()); d.dismiss(); });
  page.on('pageerror', e => log.push('page error: ' + e));
  await page.goto(BASE); await wait(800);
  await page.evaluate(async () => { for (const k of await caches.keys()) await caches.delete(k); for (const r of await navigator.serviceWorker.getRegistrations()) await r.unregister(); });
  await page.goto(BASE); await wait(800);
  if (await page.$('input[type=password]')) {
    await page.locator('input').nth(0).fill(OWNER); await page.fill('input[type=password]', PASSWORD);
    await page.keyboard.press('Enter'); await wait(1500);
  }
  // ---- made-up data
  const definitions = [
    ['deal_followup', 'Deal', '3d after updated_at', 'Remind the owner of a quiet deal'],
    ['file_mail', 'Mail', 'created', 'File a new mail on its customer'],
    ['form_mail_deal', 'Mail', 'changed filing', "Open a deal for a website contact form's mail"],
    ...Object.entries({
      Mail: ['match_mail_sender', 'label_inbound_mail', 'check_mail_attachment', 'notify_mail_owner', 'assign_mail_queue', 'archive_old_mail', 'review_unfiled_mail'],
      Deal: ['assign_deal_owner', 'schedule_deal_review', 'send_deal_reminder', 'notify_deal_team', 'check_deal_value', 'record_deal_source', 'refresh_deal_forecast'],
      Contact: ['match_contact_company', 'format_contact_phone', 'check_contact_address', 'assign_contact_owner', 'tag_new_contact', 'review_contact_source', 'remind_contact_owner'],
      Customer: ['assign_customer_owner', 'check_customer_address', 'schedule_customer_review', 'flag_duplicate_customer', 'notify_customer_team', 'review_customer_account', 'check_customer_terms'],
    }).flatMap(([entity, names]) => names.map((name, i) => [name, entity, i % 2 ? 'changed' : 'created'])),
  ];
  const initiallyPaused = ['deal_followup', 'check_customer_terms'];
  const rules = () => definitions.map(([name, entity, trigger, title = name], i) => ({
    name, entity, trigger, title, paused: paused.has(name),
    runs: { done: 12 + i * 5, skipped: i % 4, failed: failed.filter(r => r.automation === name).length,
      queued: queued.filter(r => r.automation === name).length },
  }));
  const all = [
    { id: 'r1', automation: 'file_mail', entity: 'Mail', record_id: 'm1', step: 1, attempts: 3, error: 'step 2: the Customer `c9` was not found, so the mail cannot be filed', updated_at: '2026-12-03T09:12:00Z', created_at: '2026-12-03T09:10:00Z' },
    { id: 'r2', automation: 'form_mail_deal', entity: 'Mail', record_id: 'm2', step: 0, attempts: 3, error: 'the mail has no sender address, so no contact can be found', updated_at: '2026-12-02T15:40:00Z', created_at: '2026-12-02T15:40:00Z' },
    { id: 'r3', automation: 'file_mail', entity: 'Mail', record_id: 'm3', step: 2, attempts: 1, error: 'Microsoft answered that the mailbox is busy; try again later', updated_at: '2026-11-28T08:00:00Z', created_at: '2026-11-28T08:00:00Z' },
    ...Array.from({ length: 9 }, (_, i) => {
      const at = `2026-11-${27 - i}T08:00:00Z`;
      return { id: `r${i + 4}`, automation: 'match_mail_sender', entity: 'Mail', record_id: `m${i + 4}`,
        step: 0, attempts: 1, error: 'The sender address did not match a contact.', updated_at: at, created_at: at };
    }),
  ];
  const subjects = ['Quote for Example Works', 'Website form: Hello', 'Re: delivery date', 'Invoice enquiry',
    'Re: New supplier form', 'Sample request', 'Updated shipping details', 'Quote for Oak Lane',
    'Checking stock', 'Order confirmation', 'Re: Site visit', 'New contact details'];
  let failed = all.slice(), queued = [], paused = new Set(initiallyPaused), refuse = false;
  const json = (route, b, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(b) });
  await page.route('**/api/v1/**', async route => {
    const u = new URL(route.request().url()), p = u.pathname.replace('/api/v1', ''), m = route.request().method();
    if (p === '/automations' && m === 'GET') return json(route, { items: rules() });
    if (p === '/automations/runs') return json(route, { items: failed, total: failed.length });
    let x = /^\/automations\/runs\/(\w+)\/retry$/.exec(p);
    if (x && m === 'POST') {
      if (refuse) return json(route, { error: { code: 'automation_changed', message: 'this run had made 1 of its actions when the automation was changed, so it cannot continue; the next change to the record fires the new version' } }, 409);
      const run = failed.find(r => r.id === x[1]);
      if (!run) return json(route, { error: { message: 'No failed run was found.' } }, 404);
      queued.push(run);
      failed = failed.filter(r => r.id !== x[1]); return json(route, { id: x[1], status: 'queued' });
    }
    x = /^\/automations\/(\w+)\/paused$/.exec(p);
    if (x && m === 'PUT') { const on = JSON.parse(route.request().postData()).paused; on ? paused.add(x[1]) : paused.delete(x[1]); return json(route, { name: x[1], paused: on }); }
    x = /^\/records\/Mail\/(m(\d+))$/.exec(p);
    if (x) return json(route, { id: x[1], _labels: { Mail: { [x[1]]: subjects[Number(x[2]) - 1] } } });
    return route.continue();
  });
  const STATES = {
    empty: async () => { },
    several: async () => { },
    'after-again': async () => { await page.getByRole('button', { name: 'Run again on Quote for Example Works' }).click(); await wait(800); },
    paused: async () => { await page.getByRole('radio', { name: 'Paused' }).click(); await page.getByText('Remind the owner of a quiet deal', { exact: true }).click(); },
    error: async () => { refuse = true; await page.getByRole('button', { name: 'Run again on Quote for Example Works' }).click(); await wait(800); },
  };
  for (const [name, setup] of Object.entries(STATES)) for (const [w, h] of [[390, 844], [1280, 900]]) for (const cs of ['light', 'dark']) {
    failed = name === 'empty' ? [] : all.slice(); queued = []; paused = new Set(initiallyPaused); refuse = false;
    await page.setViewportSize({ width: w, height: h }); await page.emulateMedia({ colorScheme: cs });
    await page.goto(BASE + '#/Settings'); await wait(300);
    await page.goto(BASE + '#/Automations'); await wait(1000);
    await setup(); await wait(300);
    const over = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    if (over > 0) log.push(`${name} ${w} ${cs}: the page scrolls sideways by ${over}px`);
    const tall = await page.evaluate(() => document.getElementById('main').scrollHeight + 160);
    await page.setViewportSize({ width: w, height: Math.min(tall, 7000) }); await wait(300);
    await page.screenshot({ path: `${OUT}automations-${name}-${w}-${cs}.png` });
  }
  await page.unroute('**/api/v1/**');
  return log.length ? log.join('\n') : 'ok: ' + Object.keys(STATES).length + ' states';
}
