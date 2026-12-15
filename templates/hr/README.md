# Human Resources

Manage a small team's staff records, tasks, leave and expense claims in Keelson.
The template uses MYR and UTC+8. It ships without personal records or accounts.

[Employee list](screenshots/01-employees.png) · [Staff profile](screenshots/02-profile.png) · [Approvals](screenshots/07-inbox.png) · [Mobile](screenshots/12-mobile.png)

![Leave balances showing days granted, approved, pending and remaining](screenshots/04-balances.png)

## Set up a workspace

From a checkout with the HR template built, run the following commands from
the repository root. Use a new folder for the workspace.

```sh
target/debug/keelson init --template hr hr-demo
target/debug/keelson import --contract hr-demo/contract.yaml --db hr-demo/keelson.db templates/hr/starter.jsonl
target/debug/keelson serve --contract hr-demo/contract.yaml --db hr-demo/keelson.db
```

Alternatively, choose **Human Resources** from the [gallery](screenshots/00-gallery.png).
The optional import adds four example [departments](screenshots/11-departments.png).
You can also add your own.

1. Create the administrator locally. In Settings → People, give each person
   a standard user account and the appropriate contract role. Reserve
   administrator access for people who need unrestricted data access.
2. As HR, create an employee record for each account. Set the line manager
   to a user with the manager role. Assign [onboarding tasks](screenshots/03-tasks.png)
   and activate the employee when ready.
3. Create a leave balance for each employee, type and year. Set allowances
   according to your own policy. Grant a separate balance for each type you use.
4. Test as a standard employee and a manager before adding real records.

## Permissions

| Role | Access |
| --- | --- |
| Employee | Read their profile, complete assigned tasks, request leave and claim expenses for themselves. |
| Line manager | Employee permissions plus direct reports' records and decisions on their requests. |
| HR officer | Employee permissions plus staff administration, private notes, allowances, decisions and recording payments across the company. |

Managers and HR can see drafts for the staff in their scope. HR notes are
hidden from employees and managers. Assign the HR role only to trusted staff.
An administrator can bypass role permissions.

## Daily work

- **Leave.** Select a [balance and dates](screenshots/10-request.png), save a draft
  and submit it. Pending requests can be withdrawn. A different reviewer can
  approve or decline with a reason. Only approved days reduce the balance.
  An approval that would take the balance below zero fails. Review
  [requests](screenshots/05-leave.png) and the [leave calendar](screenshots/06-calendar.png).
- **Expenses.** Add an [expense](screenshots/08-claims.png) and optionally a receipt.
  Submit to lock the amount. A manager or HR officer reviews it. HR records
  a payment reference after reimbursement. The template does not move money.
- **Reporting.** [Summaries](screenshots/09-summaries.png) show active headcount,
  open tasks and expense totals within the viewer's access.
- **Departure.** Complete outstanding decisions, enter the last working day,
  and offboard the employee. An administrator must also disable sign-in
  and revoke access separately.

## Policy limits

Leave uses inclusive whole calendar days, including weekends and holidays.
Split requests at year boundaries. Review overlaps on the calendar manually.
Approved requests are final. Keep the account and year on an existing
balance unchanged when rolling over into the next year. Create a new balance.
This starter does not calculate payroll, statutory benefits or automatic accruals.

See the [token comparison](cost.md) for the size of this template.

## Example exports

The [optional export definitions](exports.example.yaml) work with the starter
contract. Append them to a copy of the contract and validate it before creating
a workspace. In an existing workspace, propose the definitions as a contract
change. They give the HR role access to the five example reports.

On a native server, sign in as an HR officer and open
[Downloads → Available exports](screenshots/13-available-exports.png).
[Choose filters](screenshots/14-export-filters.png) and run an export.
Background jobs appear in [My downloads](screenshots/15-my-downloads.png).
Select the [in-app notice](screenshots/16-export-notification.png) to return
to the file, including on [mobile](screenshots/17-mobile-downloads.png).
See [Downloads](../../docs/downloads.md) for retention and access checks.
