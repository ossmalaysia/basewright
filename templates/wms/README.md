# Warehouse (WMS) template

A starting point for a mid-size warehouse: one or more warehouses, zones and
bins, stock by bin, receiving, putaway, picking, shipping, cycle counts and
stock adjustments. Pick it in the gallery ("Warehouse") or run
`basewright init --template wms`.

## Screenshots

Taken on this template with sample data (receiver, picker, supervisor and manager users), for review and demos. Retake them when the template or the screens change.

| | |
|---|---|
| ![Create the admin](screenshots/01-admin-sign-up.png) First sign-in creates the admin | ![Choose the template](screenshots/02-choose-template.png) The gallery offers Warehouse |
| ![Goods receipts](screenshots/03-goods-receipts.png) Goods receipts | ![Goods receipt](screenshots/06-goods-receipt.png) A received GRN with a short line |
| ![GRN PDF](screenshots/07-goods-receipt-pdf.png) The GRN document | ![Stock by bin](screenshots/04-stock-by-bin.png) Stock by bin: on hand, reserved, available |
| ![Product](screenshots/05-product-stock.png) A product with its stock by bin | ![Outbound order](screenshots/08-outbound-order.png) A released order and its pick task |
| ![Pick list on a phone](screenshots/09-phone-pick-list.png) A picker's list on a phone | ![Scan and confirm](screenshots/10-phone-scan-confirm.png) Scan the bin and item, give the quantity |
| ![Approvals](screenshots/11-approvals-inbox.png) A supervisor's approvals inbox | ![Ledger](screenshots/12-stock-ledger.png) The stock movement ledger |
| ![Summaries](screenshots/13-summaries.png) Summaries: stock by product, movements by day | |
| ![Stock by lot, FEFO](screenshots/14-product-lots-fefo.png) A FEFO product: stock by lot and expiry, the next lot to pick | ![Pick list with lots](screenshots/15-pick-list-lots.png) The pick list shows each pick's lot and expiry |

## What is in it

| Area | Entities |
|---|---|
| Layout | Warehouse, Zone, Bin |
| Master data | Product (SKU, barcode, unit cost), Supplier, Customer, AgentSkill (skills for digital employees and AI agents) |
| Stock | BinStock (one per product and bin), StockMovement (the ledger), StockTransfer |
| Inbound | Receipt, ReceiptLine (expected vs received, discrepancies) |
| Outbound | OutboundOrder, OrderLine, PickTask (scan the bin and item to confirm) |
| Control | CycleCount, CountLine (variance), Adjustment (with reason) |

Roles: `receiver`, `picker`, `supervisor`, `manager`, and `ops_bot` for automations.

### How stock works

- **The ledger is the truth.** Floor roles can read movements. `BinStock.on_hand`
  is the kept sum of its movements, `reserved` counts units on open picks,
  and `available` is the difference, or nothing once the lot has expired or
  while the bin is closed for picking. The kept balance has a floor of zero,
  and BinStock checks that enough stock remains for open picks.
- **Transfers and picks post on confirmation.** Confirm a transfer with a
  single status change to `DONE` and the destination scan. That save posts
  both legs together. Confirm a pick with a single status change to `PICKED`,
  the scans, the picked quantity and a reason if short. That save posts the
  actual picked quantity and releases the reservation. The built-in screen
  and REST use the same moves. Only confirmation can post these movements.
- **Receiving is line by line.** Add the expected lines, then select **Start
  receiving**. While the receipt is `RECEIVING`, post a positive `RECEIPT`
  movement for each quantity received against its line. The line allows up
  to 10% over the expected quantity. Select **Complete receipt** once done
  and give a reason for any shortage. Only an untouched expected receipt can
  be cancelled.
- **Approval moves post counts and adjustments.** A supervisor approves
  with one move from the record or approval inbox. The move posts the
  adjustment or one movement per count line with a variance. Movements are
  locked when their source document is final.
- **A count is held against the stock at the moment of counting.** Select
  **Enter count** on each line and give the quantity. That one save keeps the
  system quantity of that moment and locks the line. Picks, transfers and
  receipts confirmed afterwards don't change the variance, and the approval
  posts only what the counting found. To correct a line, select **Count
  again**. If an adjustment or another count is posted to a counted bin before
  the approval, it may already hold the same difference: the line shows
  *Count again*, and the count is sent back for that line. Confirm the picks
  and transfers under way in a bin before counting it: units taken off the
  shelf but not yet confirmed still look like a variance.
- **Scans are guards.** A pick needs the scanned bin and barcode to match; a
  putaway needs the destination bin. A scanner that types into the field works.
- **Pick rules by lot.** Each product has a *pick rule*. `ANY` (the default)
  picks from any bin. `FEFO` keeps stock by lot with an expiry date and makes
  picks take the earliest expiry that is still free (food, pharma,
  cosmetics). `FIFO` keeps stock by lot with its received date and picks the
  oldest first (stock that ages without expiring). Receiving must give the
  lot and its date. Picking a later lot while an older one is free needs a
  *reason to skip an older lot*, kept on the pick. Pick lists show the lot
  and expiry, transfers keep lots apart, and lot numbers are searchable for
  recalls.
- **Expired lots are not picked.** From the day after its expiry date a lot
  cannot be picked, whatever the pick rule and with or without a reason, and
  it no longer counts as the lot to pick first. A pick that is still open when
  its lot expires cannot be confirmed: cancel it and pick another lot. The
  units stay in `on_hand` until an adjustment with the reason `EXPIRED` takes
  them out. Transfers and counts of an expired lot still work, for example to
  move it to a bin of its own.
- **Bins closed for picking.** Turn *Pickable* off for bins nobody should pick
  from, such as the receiving dock or quarantine. Their stock stays in
  `on_hand`, doesn't count as available and doesn't hold up the pick rule for
  other bins. Move it to a bin for picking first. A bin with open picks can't
  be closed: confirm or cancel them first.
- **Reorder alert.** Managers hear about a product once the units that have not
  expired are at or below its reorder point, wherever they lie.
- **Approvals.** The submit move records who submitted the count or adjustment.
  Someone else approves. More than 10 units of count variance, an adjustment
  worth more than RM 500, or one of a product without a unit cost needs a
  manager. Count each stock location once per
  count. Posted adjustments are visible to ledger readers. A floor worker's
  draft or pending adjustments are visible to that worker and supervisors.
- A zone that is due gets one planned count each morning, unless it has a count
  that is not approved or cancelled yet. An approved count stamps the zone's
  `last_counted` (automations).

## Known limits and available engine features

These limits apply to the template as shipped. The engine features in the last
column are available for further customization.

| Limit | Effect | Engine feature |
|---|---|---|
| Receipt-line totals are calculated on read | Reading a line sums its receipt movements | `store: true` on a rollup (PR 78) |
| BinStock uses a numbered label and picks sort by number | The bin code appears separately | Sort by a computed value (PR 82), `{link.field}` in labels (PR 83) |
| Count lines are added by hand or by an agent | Planning a count creates its header | Lines from a `for_each` (PR 84) |
| Scan fields use ordinary text inputs | A scanner configured to send Enter can submit a dialog early | `input: barcode` fields (PR 85) |
| Documents show codes as text | Bin labels and pick lists need a layout change to print scannable codes | Barcode and QR blocks (PR 86) |
| Receipt movement timestamps are client-supplied | `posted_at` is empty if the receiving client omits it | `default: now` (PR 87) |
| Picks are allocated by a supervisor or an agent | The FEFO/FIFO rule checks the chosen lot | `first()` in automations (PR 88) |

### Upgrading an existing WMS workspace

- Replace client batches that hand-post transfer or pick movements with the
  confirmation status change and its inputs. The server creates the movements.
- Review open transfers and picks with existing movements before upgrading.
  With this contract, both confirmation and cancellation refuse those records.
  A previously posted expected receipt can move to `RECEIVING` and complete
  through the usual workflow.
- The kept `BinStock.on_hand` balance is initialized from the existing ledger
  when the contract is loaded. Existing final documents and ledger entries
  retain their history.

- Workspaces made before the *Enter count* move work out a count's variance
  from the stock at approval, so units picked between the counting and the
  approval are put back. A workspace keeps its own contract, so a newer
  Basewright does not change this. Finish or cancel the open counts first,
  then copy these from [contract.yaml](contract.yaml) and approve the change:
  `corrections` on BinStock, `count` and `count_line` on StockMovement, and
  the whole of CycleCount and CountLine. Agents and scripts then enter a count
  with `{"status": "COUNTED", "counted_qty": 22}` on the line.
- Workspaces made with Basewright 0.0.29 or earlier let staff pick a lot past
  its expiry date, and ask for a reason to skip it. A workspace keeps its own
  contract, so a newer Basewright does not change this. To add the rule, copy
  these from [contract.yaml](contract.yaml) and approve the change: `available`
  on `Product`, `expired` and `available` on `BinStock` (`expired` first), and
  `expired` with the invariant `lot_not_expired` on `PickTask`. The review
  counts the earlier picks of lots that had already expired. They stay as they
  are. Cancel the open ones.
- Workspaces made with Basewright 0.0.30 or earlier let staff pick from bins
  with *Pickable* off, and count expired units before they send the reorder
  alert. To change this, copy these and approve the change: `reserved` and the
  invariant `no_open_picks` on `Bin`, `available` on `BinStock` (after
  `expired`, see above), the invariant `bin_pickable` on `PickTask`, and
  `unexpired`, `below_reorder` and the text of `reorder_alert` for `Product`.
  Look at the bins with *Pickable* off first, because until now it changed
  nothing. Cancel their open picks.

### Optional customizations

- On `ReceiptLine.received_qty`, add `store: true` to keep the line total.
- On `StockMovement.posted_at`, add `default: now` to timestamp receipt
  movements when the client omits it.
- To allocate picks when an order is released, give `BinStock.product` nothing
  new (a `ref` is indexed) and add an automation, e.g. one pick per line from
  the lot to pick first:

  ```yaml
  allocate_line:
    run_as: ops_bot
    when: { entity: OrderLine, created: true }
    if: "first(BinStock, product, product, pick_date, 'available > 0') != null"
    do:
      - create:
          entity: PickTask
          data:
            order: "order"
            order_line: "id"
            bin_stock: "first(BinStock, product, product, pick_date, 'available > 0')"
            qty: "min(qty, first(BinStock, product, product, pick_date, 'available > 0').available)"
  ```

  The automation's role must read every pick (the rollup `reserved` counts
  them all) and the order lines: give `ops_bot` `read, create` on `PickTask`
  and `read` on `OrderLine` and `OutboundOrder`, and split the picker's
  PickTask rule into `read` for all and `update` with its `where`. The
  contract check flags the missing reads.
  For `ANY` products `pick_date` is empty, so any bin with free stock is used.
  A line larger than one lot's free stock gets the rest from a supervisor or
  an agent (or a second automation on the pick).
