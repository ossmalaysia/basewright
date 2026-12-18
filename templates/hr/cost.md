# HR template token comparison

Measured on 16 December 2026 with the `o200k_base` tokenizer in
`js-tiktoken` 1.0.21. Each UTF-8 file was counted separately, including
whitespace and comments.

| Basewright contract | Lines | Tokens |
| --- | ---: | ---: |
| CRM | 69 | 866 |
| HR 0.1 | 293 | 3,613 |
| HR 0.1 with optional reports | 344 | 4,079 |
| HR 0.2 | 437 | 5,418 |
| Warehouse | 778 | 11,580 |
| Accounting | 1,409 | 24,678 |

HR 0.2 adds 1,805 tokens (50%) over 0.1, including five reports previously
provided separately. With those reports included in both contracts, the
increase is 1,339 tokens (33%). HR 0.2 uses 53% fewer tokens than Warehouse
and 78% fewer than Accounting. Their features differ. These figures measure the
context each contract takes if read in full.

## Building with and without Basewright

The HR contract and starter data together take 5,512 tokens. The separate
Malay and Simplified Chinese dictionaries add 1,715 and 1,578 tokens,
respectively, if included in the same context. Basewright
supplies the database, API, sign-in, permission checks, audit log, forms,
approval inbox, calendar and summary screens.

For a rough planning comparison, suppose a standalone implementation used
a web framework and existing sign-in components. Budget 800–1,400 lines for
data models, permissions, APIs and workflow rules, and 1,000–1,800 for
forms, tables, approvals, calendars and summaries. At an assumed 12–18
tokens per line, the resulting application source would take about
21,600–57,600 tokens. That is a hypothetical size range. No standalone
implementation was built or benchmarked.

This comparison excludes shared framework code, gallery integration, tests,
documentation, generated assets, retries and model prompts. It cannot
establish generation cost or elapsed-time savings. Actual conversation
token usage and billing were unavailable.

## Reproduce

The 0.1 comparison uses the contract at Git commit `70c866d`, alone and
with `exports.example.yaml` appended to the same file.

After installing `js-tiktoken@1.0.21` in a scratch directory, run this
JavaScript there with `ROOT` set to the Basewright checkout.

```js
const { readFileSync } = require('node:fs');
const enc = require('js-tiktoken').getEncoding('o200k_base');
for (const file of ['crm/contract.yaml', 'hr/contract.yaml', 'hr/starter.jsonl',
                    'hr/i18n/ms.json', 'hr/i18n/zh-CN.json',
                    'wms/contract.yaml', 'accounting/contract.yaml']) {
  const source = readFileSync(process.env.ROOT + '/templates/' + file, 'utf8');
  console.log(file, enc.encode(source).length);
}
```
