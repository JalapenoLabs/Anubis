//! A connected client acting as its person, inside this process.
//!
//! An MCP tool that wants to do what one of the application's own routes
//! already does should run that route, not a second copy of its rules. The
//! route authorizes through [`crate::auth::CurrentUser`] and every guard built
//! on it, which read a browser's session; a connected client has none. So when
//! a tool dispatches a request through [`crate::mcp::ToolCall::dispatch`], the
//! framework puts a [`ConnectedClient`] on it, and `CurrentUser` admits it as
//! the person the client acts for. Everything after that is the route's own:
//! [`crate::guard::PlatformMember`], the tenant guards, the role checks, the
//! validation, and the audit event, which names the client it came through.
//!
//! # Why nothing outside the process can forge one
//!
//! It is a request extension, and extensions are values the process puts on a
//! request; nothing in a request that arrives over the network becomes one.
//! No header, cookie, or query string is read to make it, it has no public
//! constructor, and the only code that creates one is the dispatch above,
//! which takes the bearer the MCP endpoint already authenticated. The request
//! it travels on is built fresh: the tool's own `Cookie` and `Authorization`
//! headers are dropped, so the person is the only credential it carries.
//!
//! # What it does not reach
//!
//! [`crate::auth::SignedIn`] never admits it, so the routes an account needs
//! while it holds a temporary password, changing that password above all,
//! stay the browser's. And a dispatch reaches only the routes the application
//! handed the endpoint's registry ([`crate::mcp::Registry::routes`]), which is
//! where an application decides what its tools may run.

use uuid::Uuid;

use crate::auth::User;
use crate::oauth_server::Bearer;

/// The person a connected client acts for, on a request it dispatched in process.
///
/// Read it with `Option<Extension<ConnectedClient>>` in a route that wants to
/// know a request came through a connected client, or to hold it to a scope.
#[derive(Debug, Clone)]
pub struct ConnectedClient {
    caller: Bearer,
}

impl ConnectedClient {
    /// The principal for `caller`, whose bearer token the MCP endpoint
    /// already authenticated.
    pub(crate) fn new(caller: Bearer) -> Self {
        Self { caller }
    }

    /// The person the client acts for.
    #[must_use]
    pub fn user(&self) -> &User {
        &self.caller.user
    }

    /// The client's display name, as the person saw it at consent.
    #[must_use]
    pub fn client_name(&self) -> &str {
        &self.caller.client_name
    }

    /// The client's `client_id`.
    #[must_use]
    pub fn client_id(&self) -> &str {
        &self.caller.client_id
    }

    /// The grant the client's token descends from.
    #[must_use]
    pub fn grant_id(&self) -> Uuid {
        self.caller.grant_id
    }

    /// The scopes the client's token carries.
    #[must_use]
    pub fn scopes(&self) -> &[String] {
        &self.caller.scopes
    }

    /// Whether the client's token carries `scope`.
    #[must_use]
    pub fn has_scope(&self, scope: &str) -> bool {
        self.caller.has_scope(scope)
    }
}
