// what the fake Discord remembers. objects clients get as they are keep Discord's own field names

export interface User {
	id: string;
	username: string;
	global_name: string | null;
	avatar: string | null;
	bot: boolean;
	bio: string;
	pronouns: string;
}

export interface Overwrite {
	id: string;
	/** 0 for a role, 1 for a member */
	type: 0 | 1;
	allow: string;
	deny: string;
}

export const ChannelType = {
	TEXT: 0,
	DM: 1,
	VOICE: 2,
	GROUP_DM: 3,
	CATEGORY: 4,
	NEWS: 5,
	NEWS_THREAD: 10,
	PUBLIC_THREAD: 11,
	PRIVATE_THREAD: 12,
	STAGE: 13,
	FORUM: 15,
} as const;

export interface ThreadMember {
	user_id: string;
	join_timestamp: string;
}

export interface Channel {
	id: string;
	type: number;
	guild_id?: string;
	name?: string | null;
	position?: number;
	parent_id?: string | null;
	topic?: string | null;
	nsfw?: boolean;
	last_message_id: string | null;
	last_pin_timestamp?: string;
	permission_overwrites?: Overwrite[];
	rate_limit_per_user?: number;
	flags: number;
	/** who is in a DM or group DM, the viewer included, which clients don't get */
	recipients?: string[];
	owner_id?: string;
	icon?: string | null;
	available_tags?: {
		id: string;
		name: string;
		moderated: boolean;
		emoji_id: string | null;
		emoji_name: string | null;
	}[];
	applied_tags?: string[];
	thread_metadata?: {
		archived: boolean;
		locked: boolean;
		auto_archive_duration: number;
		archive_timestamp: string;
		create_timestamp: string;
		invitable?: boolean;
	};
	/** who joined a thread, which clients get in part */
	threadMembers?: ThreadMember[];
	[field: string]: unknown;
}

export interface Role {
	id: string;
	name: string;
	permissions: string;
	position: number;
	color: number;
	colors: { primary_color: number; secondary_color: number | null; tertiary_color: number | null };
	hoist: boolean;
	managed: boolean;
	mentionable: boolean;
	icon: string | null;
	unicode_emoji: string | null;
	flags: number;
}

export interface Member {
	user_id: string;
	nick: string | null;
	avatar: string | null;
	roles: string[];
	joined_at: string;
	premium_since: string | null;
	communication_disabled_until: string | null;
	deaf: boolean;
	mute: boolean;
	pending: boolean;
	flags: number;
}

export interface Guild {
	id: string;
	properties: { id: string; name: string; icon: string | null; owner_id: string; [field: string]: unknown };
	roles: Role[];
	emojis: object[];
	stickers: object[];
	members: Map<string, Member>;
	bans: Map<string, { reason: string | null }>;
}

export interface Emoji {
	id: string | null;
	name: string;
	animated?: boolean;
}

export interface Attachment {
	id: string;
	filename: string;
	size: number;
	url: string;
	proxy_url: string;
	content_type?: string;
	width?: number;
	height?: number;
	[field: string]: unknown;
}

export interface Message {
	id: string;
	channel_id: string;
	author_id: string;
	type: number;
	content: string;
	timestamp: string;
	edited_timestamp: string | null;
	tts: boolean;
	flags: number;
	mention_everyone: boolean;
	mentions: string[];
	mention_roles: string[];
	attachments: Attachment[];
	embeds: object[];
	components: object[];
	sticker_items: { id: string; name: string; format_type: number }[];
	reactions: { emoji: Emoji; users: string[] }[];
	pinned_at: string | null;
	message_reference?: { type?: number; message_id?: string; channel_id?: string; guild_id?: string };
	message_snapshots?: object[];
}

/**
 * 1 is a friend, 2 blocked, 3 an incoming request, 4 an outgoing one, and 0 nobody, to ignore someone who's
 * neither
 */
export interface Relationship {
	type: 0 | 1 | 2 | 3 | 4;
	nickname: string | null;
	since: string;
	user_ignored: boolean;
}

export interface ReadState {
	last_message_id: string;
	mention_count: number;
	last_pin_timestamp: string;
	flags: number;
	last_viewed: number | null;
}

/** what Discord knows of someone's age, which decides whether they get to see what's age-restricted */
export type Age = 'adult' | 'teen' | 'unknown';

/** what one user sees and has set up. every user that isn't a bot can sign in */
export interface Account {
	/** names the account in logs and tests, which is its username */
	label: string;
	token: string;
	user: User;
	email: string;
	age: Age;
	status: string;
	activities: object[];
	relationships: Map<string, Relationship>;
	readStates: Map<string, ReadState>;
	/** notification settings by server ID, with an empty one for DMs */
	guildSettings: Map<string, Record<string, unknown>>;
	/** settings protobufs by type, in base64 */
	settings: Map<number, string>;
	notes: Map<string, string>;
	closedDms: Set<string>;
	/** experiments the account is in, by name */
	experiments: Map<string, number>;
	/** when the account last sent something, by the ID of a channel with slowmode */
	sentAt: Map<string, number>;
	savedMessages: { channel_id: string; message_id: string; saved_at: string }[];
	/** counts changes to what's versioned in READY */
	version: number;
}

export interface VoiceState {
	user_id: string;
	guild_id: string | null;
	channel_id: string;
	session_id: string;
	self_mute: boolean;
	self_deaf: boolean;
	self_video: boolean;
}

export interface Invite {
	code: string;
	channel_id: string;
	guild_id: string;
	inviter_id: string;
	uses: number;
	max_uses: number;
	max_age: number;
	temporary: boolean;
	created_at: string;
}

export interface Upload {
	filename: string;
	data: Buffer;
	type: string;
}
