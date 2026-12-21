use crate::{call_sync, run};
use serde_json::json;

/** Signs in to `asystem.oauth.<provider>` (a sheet with the provider's page). Then `oauth.connected
{provider}` (or `oauth.failed {provider, error}`) arrives, and `secret(provider)` answers for this script. */
pub fn oauth_connect(provider: &str) {
    run(json!({"do": "oauth.connect", "provider": provider}));
}

/** Forgets the provider's tokens (for every script). */
pub fn oauth_disconnect(provider: &str) {
    run(json!({"do": "oauth.disconnect", "provider": provider}));
}

/** The provider's access token, if this script signed in to it and it's still good. None also on the first
ask after launch (the Keychain is read on a thread) and while an expired token renews:
`oauth.connected {provider, refreshed: true}` says when to ask again. Send it only to
the provider's own API; never log, store or publish it. */
pub fn secret(provider: &str) -> Option<String> {
    call_sync("secret", json!({"provider": provider})).ok()?.as_str().map(str::to_string)
}
