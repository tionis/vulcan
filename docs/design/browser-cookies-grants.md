# Connection grants approved before `browser_cookies`

**Status:** implemented (Eric, 2027-01-01: fix before 0.7.1).

## Problem

6ea12420 added the `browser_cookies` capability to permission profiles. The built-in
`unrestricted` profile allows it. Every connection grant approved before then stores an
`approved_permissions` snapshot without it. Requests, code exchanges and refreshes check
`current ⊆ approved`, so every such grant under `unrestricted` was refused with "current
permission policy is not a safe attenuation of the approved grant". On Citadel this took down
every hub service token until the operator ran `vulcan mcp connections reapprove --all`. Every
install updating to 0.7.1 would have hit the same outage.

## Rule

In `PermissionGrant::is_subset_of`, an approval that allows `execute` also covers
`browser_cookies`.

A grant that may run host programs can already read a browser's cookie store, whether through
`host.exec`, a shell, or `vulcan assets localize`. So consenting to `execute` already consents
to everything `browser_cookies` allows, and the rule adds no power a connection didn't have.
`unrestricted` allows `execute`, so its grants stay valid.

The reverse does not hold: `browser_cookies` covers nothing else. `network` does not cover it.
A custom profile that allows `browser_cookies` without `execute` still voids connections whose
approval lacks it. Those need `reapprove`, as any other widening does. The order stays
transitive, because `execute` only ever compares with `execute`.

The rule applies wherever the order is used, so also to device ceilings: a ceiling with
`execute` admits a profile with `browser_cookies`.

## Considered and rejected: withholding

The first draft withheld the capability from connections whose approval lacked it. Their
sessions would have run with the capability denied, instead of the connection being voided.
An adversarial review found three problems:

1. **Leaks.** A granted session carries only its profile name. The web app API, custom tools,
   config tools, auto-commit and asset localization each resolve that name again, so each would
   have needed plumbing to deny the capability.
2. **Broken sessions.** Putting the withheld set into session equality made a re-approval
   answer 403 rather than 404, so live sessions broke instead of re-initializing.
3. **Bundled consent.** `reapprove --all` would have granted cookie-store access along with
   unrelated re-approvals.

The review also noted that under `unrestricted` withholding protects nothing, because
`execute` reaches the cookie store anyway. That observation is the rule above.
