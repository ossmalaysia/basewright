# Suspend a linked account on a lifecycle move

An authorized person can close a membership and suspend the linked Basewright account in the same transaction. This feature is opt-in. Suspension takes effect when the move commits. A date field by itself never schedules an access change.

```yaml
roles:
  operator: { title: Operator }
entities:
  Membership:
    fields:
      account: { type: user, required: true, unique: true }
      status: { type: enum, values: [Active, Inactive], default: Active }
    lifecycle:
      field: status
      initial: Active
      states: [Active, Inactive]
      terminal: [Inactive]
      lock_terminal: true
      transitions:
        - name: deactivate
          from: [Active]
          to: Inactive
          roles: [operator]
          suspend_user: account
    access:
      - { roles: [operator], allow: [read, update] }
```

## Granting the authority

1. Review every role, inherited role and record update permission that allows the move. Grant those roles only to people who should suspend linked accounts. Add row conditions to restrict the records an operator can manage.
2. Sign in as an owner to create the membership and select the account. A person can also create their own link if the contract permits creation. The engine stores the binding separately from the record. It prevents switching the account afterwards, including during a transition.
3. A signed-in operator or owner can move the record to Inactive. The target must have Basewright access level `use`. Owners, builders and the person making the move are protected. A key, delegated OAuth token, automation or development access cannot create these bindings, suspend someone or reactivate an account.
4. Check the account in **Settings → People**. The owner endpoint `GET /api/v1/users` includes a boolean `suspended` flag. Audit entries identify the move's source record and the account.

Use a required, unique `user` field. Keep it out of transition `set` and `inputs`. All moves into the affected state must use the same `suspend_user` field. The state must differ from the initial state. Every suspension move must declare explicit contract roles.

The bulk import path bypasses lifecycle moves. Imported records and records created before the feature have no verified binding. An owner must review and personally make any suspension move on these records. Reconcile already inactive records separately during migration. An import never grants an operator permission to suspend an arbitrary account.

## Access and recovery

Suspension preserves the account, password hash, roles and record history. It invalidates browser sessions, OAuth grants and pending authorization codes, and removes push subscriptions. The account cannot sign in, act as an approver or supply a new `current_owner` stamp while suspended. A failed write rolls back the suspension and revocation together.

A key that a person made in Settings, or with another key of theirs, stops while they are suspended and is deleted when they are removed. Keys from the command line belong to nobody and keep working, as do keys made with one: review and revoke those separately. In 0.0.32 and earlier, a key made with another key belonged to nobody too, and those keys stay that way. The audit log shows which key made one. Reassign pending work explicitly and review any external accounts with their providers.

To restore access, a signed-in owner can choose **Reactivate** or send `POST /api/v1/users/{name}/reactivate` with an empty JSON object. This restores the ability to sign in with the current password. The person must start a fresh session. The membership record remains unchanged. Updating a record or removing the contract rule never reactivates an account. An owner can also remove the account directly while suspended. Removal clears its prior suspension bindings. Avoid recycling account names because other historical records still reference names.
