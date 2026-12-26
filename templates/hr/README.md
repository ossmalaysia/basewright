# Human Resources 0.2.0

Manage employees, onboarding, leave and expenses for a small team. The template
uses MYR and UTC+8. It includes four sample departments and no personal data.
It runs on a native Basewright server and on the Cloudflare Worker.

[Staff profile](screenshots/02-profile.png) · [Work calendars](screenshots/18-work-calendars.png) · [Approvals](screenshots/07-inbox.png) · [Mobile](screenshots/12-mobile.png)

![Leave requests with working days and half-day periods](screenshots/05-leave.png)

## Try it locally

With Basewright 0.0.15 installed, run these commands from the directory containing
this README. Use a fresh folder. Copying the contract and translations also works
when the installed gallery still ships the earlier template.

```sh
mkdir hr-demo && cp -R contract.yaml i18n hr-demo/
cd hr-demo
basewright validate contract.yaml
basewright import --db basewright.db --check-refs ../starter.jsonl
basewright serve --db basewright.db
```

In the gallery, the box under the template loads the same four departments.
Skip the import, or clear the box, to create your own. Choose English, Bahasa Melayu
or Simplified Chinese under **Settings → Language**. Missing translations
keep their original labels.

1. Create the administrator locally. Under **Settings → People**, create
   standard user accounts and assign the roles below.
2. As the signed-in administrator, create each employee profile and link the
   correct account. The link is permanent. Select a line manager with the
   manager role. An optional profile photo accepts JPEG, PNG or WebP up to 1 MiB.
3. As HR, assign [tasks](screenshots/03-tasks.png), activate the employee
   and set [leave balances](screenshots/04-balances.png).
4. Test each role with sample accounts before adding personal information.

| Role | Access |
| --- | --- |
| Employee | Read their profile, complete tasks and submit their own requests. |
| Line manager | Employee access plus direct reports' records and decisions on their requests. |
| HR officer | Employee access plus staff updates, private notes, allowances, reviews, cancellations, payments, reports and offboarding across the company. |

Managers and HR can see drafts within their scope. Managers cannot read HR
notes unless also granted HR access. Administrators have unrestricted access.

## Leave

Create a balance for each employee, leave type and year. Grant whole or half
days. Leave the calendar blank for Monday through Friday with no holiday
exceptions. To customize it, create a **Work calendar** before granting leave.
For example, a team that works an extra Saturday and observes a Friday holiday
could use the following values.

| Field | Example |
| --- | --- |
| Name | Support 2026 |
| Weekdays | `mon,tue,wed,thu,fri` |
| Non-working dates | `2026-12-25` |
| Extra working dates | `2026-12-19` |

Enter comma-separated dates and maintain local holidays yourself. A date cannot
appear on both lists. HR can add calendars and read them. Keep calendars and
balance assignments stable once used, since changes can affect earlier totals.
Create a fresh balance for each new year.

- [Request leave](screenshots/10-request.png) by selecting the assigned work
  calendar first, or leave it blank for the default schedule. Select a matching
  balance and inclusive dates within its year. The server rejects a different
  calendar even if the dates would produce the same charge.
  Split requests at year boundaries. Morning and afternoon each
  charge half a day on one working date.
- Submit to reserve the date range. Pending and approved requests block
  overlapping dates across all leave types for that employee. Opposite halves
  of one day can coexist. A full-day range reserves the full interval, even
  where individual dates carry no charge.
- A different manager in scope or HR officer can approve or decline. Declining
  requires a reason. Only approvals debit the allowance. An approval that
  would leave a negative balance fails.
- Withdraw your own pending request. For an approved request, a different HR
  officer can **Cancel approved leave** with a reason. The [history](screenshots/20-cancellation.png) retains
  both decisions, the balance is restored and the cancelled request disappears
  from the [approved leave calendar](screenshots/06-calendar.png).

## Claims and reports

Save an [expense](screenshots/08-claims.png) as a draft, then add the
[receipt](screenshots/19-receipt.png), issuer and receipt number before
submitting. Attach PDF, JPEG or PNG up to 5 MiB. Use the issuer's full reference,
including the branch prefix if needed. Vertical bars are reserved.

A different reviewer approves the locked amount. After reimbursement, HR records
a unique reference for that claim. The template records payments made elsewhere.
Across the workspace, pending, approved and paid claims reserve the combination
of issuer and receipt number. Paid claims also reserve the payment reference.
Both checks ignore case and surrounding spaces. They do not check the contents
of the attachment or verify bank settlement.

HR can run five reports from [Downloads](screenshots/13-available-exports.png).
The employee directory and annual balances run in the background and expire
after seven days. Expense reports expire after 24 hours. Leave requests use
automatic execution and the onboarding checklist downloads immediately.
[Filter reports](screenshots/14-export-filters.png), then use the
[completion notification](screenshots/16-export-notification.png) or
[My downloads](screenshots/15-my-downloads.png) to retrieve background files.
The legacy `exports.example.yaml` is for 0.1 installations only. Version 0.2
already declares all five exports.

## Leaving the company

Reassign reports and pending work first. Complete outstanding tasks and
reconcile leave. As another signed-in HR officer, select **Offboard and suspend
access** and supply a last working day from the start date through today.
Suspension happens immediately upon saving. There is no scheduled cutoff.
Basewright revokes sessions and blocks sign-in. Review service keys and external
accounts separately. Owners and builders are protected. Only an administrator
can reactivate an account, and the exited profile stays closed.

## Existing workspaces and limits

Back up the database, contract and files and test changes on a copy first.
Review existing employee links, holiday rules and leave totals, fill missing
portions with `Full`, reconcile overlaps, and check missing receipts and duplicate
references before proposing a contract change. Review any existing export
definitions. Older or imported employee links require the administrator to
perform offboarding personally. Reconcile previously exited accounts separately.

The template does not calculate accruals, attendance, payroll or Malaysian
statutory submissions. See the [token comparison](cost.md) for template size.
