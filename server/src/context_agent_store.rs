//! Context proposal identities are durable; no count-based retention or resend queue.
use rusqlite::Connection;
pub const SCHEMA: &str = include_str!("context_agent.sql");
pub fn open(path: &str) -> Result<Connection,String> { crate::open(path) }
