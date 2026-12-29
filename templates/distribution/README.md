# Distribution ERP

A pilot for a Malaysian distributor selling physical goods in MYR. Sales, purchasing, dispatch and accounts share one contract, one Basewright instance and one database. The 28 entities include the accounting workflows and the order and stock rules. English labels are in the contract, with Bahasa Melayu and Simplified Chinese translations under `i18n/`.

## Start a new workspace

With a build containing this template, choose **Distribution ERP** in the gallery or run `basewright init --template distribution distribution-demo`. The gallery also loads the starter accounts and tax codes unless you clear the box. After `basewright init`, import them once, before entering transactions.

For the standalone download and the published Basewright 0.0.15 binary, start in `templates/distribution/`. Use a fresh folder and a local database. These commands assume `basewright` is on your PATH.

```sh
mkdir distribution-demo && cp -R contract.yaml i18n distribution-demo/
cd distribution-demo
basewright validate contract.yaml
basewright import --db basewright.db --check-refs ../starter.jsonl
basewright serve --db basewright.db --host 127.0.0.1 --port 8080
```

Open [the local workspace](http://127.0.0.1:8080) and create the first admin. Assign roles under People. Use different users to submit and approve documents.

1. A `finance_manager` creates the company profile with key `main`, then creates and opens the fiscal year. This creates the monthly posting periods.
2. Create a customer with receivables account 1100, a supplier with payables account 2000 and a goods item with sales account 4000 and purchase account 5000. Use bank account 1010 for the example receipts.
3. A `buyer` submits a purchase order. An `ops_manager` approves it. The `warehouse` user receives the goods against the supplier delivery note. Accounts can start a bill from this receipt.
4. A `sales` user starts a quotation from an opportunity or a new sales order. Add up to 200 lines and submit for review. An `ops_manager` approves the quote. Sales confirms the customer's order and Basewright creates a dispatch record for each line.
5. In **Dispatch queue**, choose **Reserve delivery**. The suggested quantity is the lesser of available stock and the unreserved order quantity. Pick, pack and ship with a carrier reference. Record the recipient and upload proof of delivery. A cancellation before shipment releases the reservation.
6. A `clerk` starts an invoice from each delivered shipment and records receipts against issued invoices. An `accountant` can also post supplier bills, journals and reconciliations. The `finance_manager` approves payments and controls periods. Use `auditor` for read-only review.

## Reproduce the split delivery

From the repository or extracted archive root, run the HTTP test with Python 3 and a native Basewright binary. It uses a temporary SQLite database and generated credentials. To test a running deployment instead, such as the Cloudflare Worker, give `--url` and `--setup-code` of a fresh workspace.

```sh
python3 scripts/distribution-smoke.py --binary "$(command -v basewright)"
```

The test orders 100 units at RM10, buys them in two batches at RM6 each and uses no tax. Two simultaneous attempts to reserve 40 units against 60 available must produce exactly one reservation. Cancelling it restores the full 60.

| Step | Units on hand | Units left to ship | Customer owes | Supplier owed |
|---|---:|---:|---:|---:|
| Receive and bill 60, confirm order | 60 | 100 | RM0 | RM360 |
| Deliver and invoice 60 | 0 | 40 | RM600 | RM360 |
| Receive RM400 | 0 | 40 | RM200 | RM360 |
| Receive and bill 40, deliver and invoice 40 | 0 | 0 | RM600 | RM600 |
| Collect remaining RM200 and RM400 | 0 | 0 | RM0 | RM600 |

Each side of the ledger totals RM2,600 from RM600 in supplier bills, RM1,000 in sales invoices and RM1,000 in receipts. Supplier payment is outside this scenario. The test also checks approval permissions, credit limits, duplicate billing, proof of delivery, excess payments, translations and the background dispatch export.

[Dispatch after 60 units](screenshots/01-dispatch.png) · [Confirmed order](screenshots/02-order.png) · [First invoice](screenshots/03-invoice.png) · [Mobile dispatch](screenshots/04-mobile.png) · [Ledger](screenshots/05-ledger.png) · [Deliveries](screenshots/06-deliveries.png)

## Rounding

Amounts, discounts and SST use `round_exact()`, so half a sen always goes up.
A workspace made from an earlier version keeps `round()`, and its issued
invoices keep their amounts. To switch it, see "Money" in `docs/spec.md`.

## Pilot limits

- Stock is pooled across one location. Each purchase order receives one SKU in full. Each delivery covers one order line and has its own invoice. Use separate purchase orders for separate receipts.
- Credit at confirmation checks posted customer balance plus this order's pre-tax total against a positive limit. Other unbilled orders are excluded. Standalone accounting documents are still possible.
- Stock quantities follow receipts and shipments. Inventory valuation, cost-of-goods-sold adjustments and physical returns need separate procedures. Credit notes alone do not return goods to stock.
- An invoice or bill can be on a receipt or payment only once, so two lines cannot pay it twice. A workspace made before this rule needs `unique: [receipt, invoice]` on ReceiptLine and `unique: [payment, bill]` on PaymentLine added to its own contract.
- Review account and tax settings before use. This template has no MyInvois submission integration.
