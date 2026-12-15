//! Discord channel type numbers.

pub const TEXT: u64 = 0;
pub const DM: u64 = 1;
pub const VOICE: u64 = 2;
pub const GROUP_DM: u64 = 3;
pub const CATEGORY: u64 = 4;
pub const ANNOUNCEMENT: u64 = 5;
pub const ANNOUNCEMENT_THREAD: u64 = 10;
pub const PUBLIC_THREAD: u64 = 11;
pub const PRIVATE_THREAD: u64 = 12;
pub const STAGE_VOICE: u64 = 13;
pub const DIRECTORY: u64 = 14;
pub const FORUM: u64 = 15;
pub const MEDIA: u64 = 16;
/// undocumented app channel type (named `AppChannelPage` in Phoenix).
pub const APP: u64 = 20;

/// threads, and forum and media posts.
pub fn is_thread_type(kind: u64) -> bool {
	matches!(kind, ANNOUNCEMENT_THREAD | PUBLIC_THREAD | PRIVATE_THREAD)
}

/// channels whose messages are all posts.
pub fn is_forum_type(kind: u64) -> bool {
	matches!(kind, FORUM | MEDIA)
}
