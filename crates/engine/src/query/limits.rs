//! Resource bounds shared by query construction, scripting, and planning.
pub const MAX_QUERY_NODES: usize = 4096;
pub const MAX_QUERY_DEPTH: usize = 128;
pub const MAX_EXECUTION_CURSORS: usize = 16384;
pub const MAX_SCRIPT_BYTES: usize = 256 * 1024;
pub const MAX_SCRIPT_OPERATIONS: u64 = 100_000;
pub const MAX_EXPRESSION_DEPTH: usize = 64;
pub const MAX_CALL_DEPTH: usize = 32;
pub const MAX_STRING_BYTES: usize = 64 * 1024;
pub const MAX_ARRAY_ITEMS: usize = 4096;
pub const MAX_MAP_ITEMS: usize = 1024;
pub const MAX_VARIABLES: usize = 1024;
pub const MAX_FUNCTIONS: usize = 128;
