# Paging through approvals

A lifecycle transition with `approval: true` makes its source states eligible
for the approval inbox. Basewright checks read access, update access, the
transition's roles, locks and record rules. The inbox checks linked records individually.
It treats unreadable details and pending inputs as unknown, and omits a
decision if visible facts already rule it out. Each decision has two flags.
`needs_input` means a rule reads the decision's inputs, so the result is known
only once they are filled in. `guard_hidden` says the result is still open
because a rule uses details you cannot see. Both can be true.
An ordinary versioned record update makes the decision, and runs the checks
again with the supplied inputs.

## Read a page

Use `GET /api/v1/inbox?limit=50` or the MCP tool `my_pending_approvals`.
The default page size is 50 and the maximum is 200. Optionally use `entity`
to restrict the result to a single entity. REST also accepts repeated
`entity` parameters.

A response includes `items`, `count`, `truncated`, `can_approve` and `_labels`.
When more approvals may follow, it also includes `next_cursor`. Pass that
string unchanged as the next request's `cursor`, URL-encoding it once for
REST. Keep the same user and filters. Stop when there is no `next_cursor`.

```js
async function* approvals(entity) {
  const query = new URLSearchParams({ limit: '50', entity })
  for (;;) {
    const response = await fetch('/api/v1/inbox?' + query)
    if (!response.ok) throw new Error('Could not read approvals')
    const page = await response.json()
    yield* page.items
    if (!page.next_cursor) break
    query.set('cursor', page.next_cursor)
  }
}
```

## Interpret the results

Each request evaluates up to 200 candidate records and may pause earlier
when a decision check exhausts the time budget. The `count` is the number
of eligible approvals found in this scan. A small page limit can return
fewer items than the count. Consecutive scans can overlap, so sum the
number of returned items to count approvals in a stable queue. A scan
with zero eligible approvals can still have a continuation.

Records sort by last change, entity name and record ID, all descending.
The normal cursor continues after the last returned record. If no
candidate is eligible, the cursor advances by the number examined per
source, avoiding disclosure of hidden record identifiers or timestamps.
This is a live queue. New work can appear ahead of the cursor and changes
during a walk can affect which records appear. Refresh from the first
page after deciding, changing filters or changing permissions.
