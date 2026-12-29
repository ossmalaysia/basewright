# Accounting template

Double-entry accounting for a Malaysian SME: chart of accounts, sales
invoices with credit and debit notes, supplier bills, receipts, payments with
approval, journals, SST, bank reconciliation, monthly period closing and the
financial reports. Pick it in the gallery ("Accounting") or run
`basewright init --template accounting`.

It covers the everyday modules of a desktop SME accounting package (customer,
supplier, cash book, general ledger, tax and reports) as an original design on
Basewright: every posting is made by the engine from a document's own move, so
the ledger cannot be typed into, edited or left unbalanced.

## Screenshots

Taken on this template with sample data (clerk, accountant, finance manager
and auditor users). Retake them when the template or the screens change.
Run `python3 scripts/dashboards-smoke.py --screenshots templates/accounting/screenshots` for the Owner dashboard.

| | |
|---|---|
| ![Create the admin](screenshots/01-admin-sign-up.png) First sign-in creates the admin | ![Choose the template](screenshots/02-choose-template.png) The gallery offers Accounting |
| ![Sales invoices](screenshots/03-sales-invoices.png) Invoices, credit notes and what is still owed | ![Issued invoice](screenshots/05-invoice-issued.png) An issued invoice: locked, its lines and its postings |
| ![Invoice PDF](screenshots/pdf-invoice.png) The tax invoice | ![Customer](screenshots/09-customer.png) A customer: balance, open invoices, account postings |
| ![Supplier bill](screenshots/11-supplier-bill.png) A posted supplier bill, SST paid as part of the cost | ![Receipt](screenshots/15-receipt.png) A receipt paying part of an invoice |
| ![Official receipt PDF](screenshots/pdf-official-receipt.png) The official receipt | ![Approvals](screenshots/19-approvals-inbox.png) A payment waiting for the finance manager |
| ![Payment voucher PDF](screenshots/pdf-payment-voucher.png) The payment voucher | ![Bank reconciliation](screenshots/21-bank-reconciliation-open.png) Bank reconciliation: tick what is on the statement |
| ![Journal](screenshots/24-journal.png) A posted opening-balance journal | ![General ledger](screenshots/25-general-ledger.png) The general ledger |
| ![Periods](screenshots/28-periods.png) Monthly periods, debits and credits per month | ![Chart of accounts](screenshots/30-chart-of-accounts.png) The chart of accounts with balances |
| ![Reports](screenshots/36-reports.png) Reports: trial balance, P&L, balance sheet, SST, ageing | ![Phone](screenshots/38-phone-invoices.png) Invoices on a phone |
| ![Owner dashboard](screenshots/40-owner-dashboard.png) Sales, spending and receivables | ![Owner dashboard on a phone](screenshots/41-owner-dashboard-phone.png) Owner dashboard on a phone |

## What is in it

| Area | Entities |
|---|---|
| Setup | CompanyProfile, Account (chart of accounts), TaxCode, Item, AgentSkill (skills for digital employees and AI agents) |
| Sales (receivables) | Customer, SalesInvoice (invoice, debit note, credit note), SalesInvoiceLine |
| Purchases (payables) | Supplier, PurchaseBill (bill, credit note), PurchaseBillLine |
| Cash and bank | Receipt, ReceiptLine, Payment, PaymentLine, BankReconciliation, ReconLine |
| General ledger | JournalEntry, JournalLine, Posting (the ledger), FiscalYear, FiscalPeriod |

Roles: `clerk` (enters invoices, receipts, bills and payments), `accountant`
(also posts bills and journals, voids, reconciles the bank), `finance_manager`
(also approves payments, opens years, closes periods), `auditor` (reads
everything, changes nothing) and `acct_bot` for automations.

## How the books work

- **The ledger is the truth.** `Posting` holds one debit or one credit to one
  account. Postings are made only by the `creates:` of a document's posting
  move (issue, post, approve), in the same save as the move. The document is
  then locked (`lock_states`), so its postings are locked with it: nobody, an
  admin included, can add, change or delete one. A mistake is corrected by
  voiding or reversing the document, which posts the opposite entries.
- **Balances are kept, not typed.** Account, customer, supplier and period
  balances are stored rollups (`store: true`) of the postings, so reading
  them costs one row however long the ledger grows.
- **Every document balances by construction.** What each move posts:

  | Document | Debit | Credit |
  |---|---|---|
  | Sales invoice / debit note | customer's receivables: total | each line's sales account: amount; SST payable: SST |
  | Credit note | the sales accounts and SST, reversed | receivables: total |
  | Supplier bill | each line's expense or asset account: amount + SST paid | supplier's payables: total |
  | Receipt | the bank: total | receivables per invoice or advance; income account + SST for other income |
  | Payment (on approval) | payables per bill or advance; expense account for direct expenses | the bank: total |
  | Journal | its debit lines | its credit lines (they must agree before it posts) |
  | Void / reverse | the same entries the other way round, dated as the original |

- **Periods.** Opening a financial year makes its twelve monthly periods.
  Every document takes the period of its date (an automation fills it in a
  moment after the date is set or changed). Nothing posts, voids or reverses
  in a closed period; only a finance manager closes or reopens one, and a
  closed year cannot be reopened.
- **Paying and crediting.** A receipt or payment line names the invoice or
  bill it pays and cannot be more than what is still owed when it is posted.
  An invoice or bill can be on a receipt or payment only once, so two lines
  cannot pay it twice (a workspace made before this rule needs
  `unique: [receipt, invoice]` on ReceiptLine and `unique: [payment, bill]` on
  PaymentLine added to its own contract);
  a credit note names the invoice it corrects. Invoices and bills show
  paid, credited, outstanding, due date, days overdue and an ageing bucket.
- **SST.** Tax codes are records, so a rate change is a new code, not a
  contract change. Sales SST goes to SST payable. SST paid on purchases is
  part of the cost unless the purchase tax code names an account. Every
  taxed posting keeps its tax code, taxable amount and tax, which the SST
  summary adds up per code and month for the return.
- **Approvals.** A payment is prepared by a clerk and approved and posted by
  a finance manager who did not prepare it, from the approvals inbox.
- **Bank reconciliation.** A new reconciliation lists the bank account's
  postings not yet cleared; tick those on the statement. It completes when the
  ticked amounts bring the statement's opening balance to its closing
  balance. A cleared receipt or payment can no longer be voided.

## Reports (Summaries)

Open **Dashboards → Owner dashboard** for this month’s net profit, sales,
spending by account and top customers. Pick another period or enter dates.
Sales by month keeps the latest twelve months and compares them with the
previous year. Money owed to us and receivables ageing show open invoices
today. The customer filter applies to those two tiles. The other tiles keep
the whole ledger.

Sales uses the same sales postings as Sales by month, before tax. Credit notes
and voids reduce sales. Top customers follows each posting’s sales invoice to
its customer. Sales without an invoice share an unassigned group. Spending
shows expense debits less credits, including costs of sales and tax expenses.
Select a group to see the records, or switch a chart to its table.

The clerk, accountant, finance manager, auditor and accounting automations
roles can all read the seven tiles under the existing invoice and posting
rules. Anyone who can read only invoices sees the two receivables tiles.
An account without access to either source has no dashboard.

Trial balance, profit and loss (by category and account), net profit,
profit by month, balance sheet (with current year earnings until the year is
closed to retained earnings), balance sheet totals, receivables and payables
ageing, SST summary, sales by month, and cash in and out by bank account.
Dated reports accept a date range. Open a group for its records. The two
ageing reports show current balances grouped by days overdue.

## Starting a company

1. Choose the template and leave its box ticked, to start with a chart of
   accounts and tax codes (47 accounts for a typical Sdn Bhd, SST codes SV-8,
   SV-6, ST-10, ST-5 and purchase codes). To add them later, stop the server and
   load `starter.jsonl` in this folder: `basewright import --contract
   contract.yaml starter.jsonl` (see `docs/import.md`). Change or add accounts to
   suit; the ones marked "Default account for" are what new customers,
   suppliers and SST use.
2. Fill in the company profile (keep its key `main`): it is printed on every
   invoice and receipt.
3. Create the financial year with its first day and open it.
4. Post the opening balances as an `OPENING` journal, with receivables and
   payables lines naming their customer or supplier.
5. Add people with their roles in Settings → People.

## Rounding

Amounts, discounts and SST use `round_exact()`, so half a sen always goes up.
A workspace made from an earlier version keeps `round()`, and its issued
invoices keep their amounts. To switch it, see "Money" in `docs/spec.md`.

## Not in this version

- One currency (MYR). Foreign-currency invoices with exchange gains and
  losses need a currency, rate and base amount on each document.
- LHDN e-invoicing (MyInvois): customers and suppliers carry TIN, registration
  and SST numbers, but submitting needs an outbound connector (see below).
- Year-end close is a journal the accountant posts (P&L accounts to retained
  earnings); it is not generated. Read the year's reports and Owner dashboard
  before posting the closing journal. It clears the income and expense accounts,
  so sales and profit for the year can show zero and the closing month can show a loss.
- Stock, purchase orders, quotations and delivery orders: pair with the
  Warehouse template or add them.
- Recurring invoices, statements of account as a PDF with a running balance,
  cost centres and projects.

## Build cost

Token spend and time with and without Basewright: see [cost.md](cost.md).

## Engine findings

Found while building this template; none is changed here; each is proposed
separately:

- **Contract check speed with `creates:`.** This contract (11 moves that
  post, 42 `creates` entries) took about 10 s to check in a release build
  (about 50 s in debug). Fixed in #100: the check now shares the access cache
  and takes about 0.2 s.
- **App settings.** A document cannot read a single settings record (company
  name, default accounts), and a default or computed value cannot look a
  record up by value. The template works around both with a `CompanyProfile`
  keyed `main` and automations that fill `period` and `company` with
  `find()`, which arrive a moment after the save.
- **One message per guard.** A posting move checks several things (lines,
  period open, account set, not over what is owed) and can only say all of
  them in one message.
- **A computed link cannot be followed** (`post_account.category`), so the
  invoice line repeats each value it needs through the stored links.
- **Report layout.** Views give rows, not a formatted statement with
  subtotals, comparatives or a running balance, and cannot be printed.
- **`for_each` in automations stops at 50 records**, so a bank account with
  more than 50 uncleared postings cannot list them on a new reconciliation.
- **No outbound calls**, so e-invoice submission is not possible yet.

## Testing it

`crates/basewright/src/accounting_template_tests.rs` checks that the template
loads, is offered, posts a balanced invoice, refuses a direct posting, an
over-payment and a second line for the same invoice or bill, and that a closed period takes no more postings. A second test
checks all seven dashboard answers against hand-calculated totals and the
same reports, including a credit note, a void and different access rights.
