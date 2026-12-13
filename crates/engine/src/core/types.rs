/// Nonzero document identity. Zero is reserved for disk padding, never a document.
pub type DocId = std::num::NonZeroU32;

// Preserve the niche needed by cursor positions and batch slots.
const _: () = assert!(std::mem::size_of::<Option<DocId>>() == std::mem::size_of::<u32>());
