# Microsoft 365 sign-in for Fred

Fred reads mail and calendar through Microsoft Graph. Archiving is a separate,
opt-in grant (`Mail.ReadWrite`). Both sign in the same way: you press **Open
Microsoft sign-in** in the Nostromo app on the Mac that runs the daemon, and
finish in the browser. The daemon never opens a browser itself.

The sign-in is the OAuth authorization code flow with PKCE. Microsoft sends the
browser back to a listener the daemon opens on loopback for that one sign-in, so
the link only works on the daemon's Mac and expires after 10 minutes. Phones and
other paired devices are not sent the link.

If the `m365` CLI is installed and signed in, Fred borrows its token for reading
and no sign-in is asked for.

## 1. Configure

In `config.toml`:

```toml
graph_client_id = "<application (client) ID of your Entra app registration>"
graph_tenant = "<directory (tenant) ID>"   # default: "common"
```

## 2. Register the redirect address in Entra

This is a manual step. In the app registration:

1. Open **Authentication**.
2. **Add a platform**, then choose **Mobile and desktop applications**.
3. Under **Custom redirect URIs**, add `http://localhost`.

Use exactly that: no port and no path. Do not add it under **Web** or
**Single-page application**. No client secret is needed; do not create one for
Nostromo.

Entra ignores the port of a `localhost` redirect address but matches the path,
which is why none is used.

## When a sign-in fails

The Nostromo app and the browser tab show one of these:

| Message | What it means | What to do |
|---|---|---|
| Your Microsoft 365 admin has to approve Nostromo before you can sign in. | AADSTS90094, AADSTS90095 or `consent_required`. For the archive grant the app says "Your Microsoft 365 admin has to approve this permission for Nostromo." | Ask the admin to approve the app. |
| The Microsoft sign-in was declined. | You cancelled, or declined the permissions (AADSTS65004, `access_denied`). | Sign in again and accept. |
| Microsoft does not have this redirect address registered (AADSTS50011). | The redirect address is missing. | Do step 2. |
| Your organisation's sign-in policy blocked this sign-in (AADSTS53003). | A Conditional Access policy refused it. | Ask your Microsoft 365 admin. |
| Microsoft refused the sign-in (AADSTS...). | Any other refusal. | Give the number to your admin. |
| Could not reach Microsoft. Please try again. | The token service gave no answer. | Try again. |
| Permission to change mail was not included in the sign-in, so it was not saved. | The archive grant came back without `Mail.ReadWrite`. | Check the app's permissions, then enable archive again. |
| The sign-in link expired. | Nobody finished within 10 minutes. | Use the new link. |

**AADSTS50011 is shown only by Microsoft.** When the redirect address is not
registered, Microsoft shows the error on its own page and does not send the
browser back, so Nostromo sees only an expired link. If Microsoft's page showed
AADSTS50011, do step 2.

## Device code (headless hosts only)

```toml
graph_device_code = true   # default: false
```

Both sign-ins then show a code to type at Microsoft's device login page, from any
device. Use it only when no browser can reach the daemon's loopback address, for
example on a headless host.

- The app registration needs **Authentication**, **Allow public client flows**
  set to **Yes**.
- A tenant that blocks device code flow will refuse it.
- A failed browser sign-in never falls back to device code.

## Decisions

1. **Browser sign-in is the default for both grants.**
2. **Device code is an explicit opt-in** (`graph_device_code = true`, both
   grants), for headless hosts. There is no automatic fallback, which would
   retry a flow an admin may have blocked.
3. **The redirect URI is `http://localhost:<port>` with no path**, so it matches
   a registered `http://localhost`. (Google's sign-in keeps its own
   `127.0.0.1` address; see [google-setup.md](google-setup.md).)

The authorize request sends `prompt=select_account`, not `prompt=consent`, which
would ask you to consent even to an app your admin has already approved.

Existing token files keep working: a saved sign-in is used and refreshed as
before.
