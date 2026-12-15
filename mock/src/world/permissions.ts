import type { Channel, Guild } from './types.ts';

/** Discord permission flag bitmasks */
export const Permission = {
	CREATE_INSTANT_INVITE: 1n << 0n,
	KICK_MEMBERS: 1n << 1n,
	BAN_MEMBERS: 1n << 2n,
	ADMINISTRATOR: 1n << 3n,
	MANAGE_CHANNELS: 1n << 4n,
	MANAGE_GUILD: 1n << 5n,
	ADD_REACTIONS: 1n << 6n,
	STREAM: 1n << 9n,
	VIEW_CHANNEL: 1n << 10n,
	SEND_MESSAGES: 1n << 11n,
	MANAGE_MESSAGES: 1n << 13n,
	EMBED_LINKS: 1n << 14n,
	ATTACH_FILES: 1n << 15n,
	READ_MESSAGE_HISTORY: 1n << 16n,
	MENTION_EVERYONE: 1n << 17n,
	USE_EXTERNAL_EMOJIS: 1n << 18n,
	CONNECT: 1n << 20n,
	SPEAK: 1n << 21n,
	USE_VOICE_ACTIVITY: 1n << 25n,
	CHANGE_NICKNAME: 1n << 26n,
	MANAGE_NICKNAMES: 1n << 27n,
	MANAGE_ROLES: 1n << 28n,
	USE_APPLICATION_COMMANDS: 1n << 31n,
	REQUEST_TO_SPEAK: 1n << 32n,
	MANAGE_THREADS: 1n << 34n,
	CREATE_PUBLIC_THREADS: 1n << 35n,
	CREATE_PRIVATE_THREADS: 1n << 36n,
	USE_EXTERNAL_STICKERS: 1n << 37n,
	SEND_MESSAGES_IN_THREADS: 1n << 38n,
	USE_ACTIVITIES: 1n << 39n,
	MODERATE_MEMBERS: 1n << 40n,
	USE_SOUNDBOARD: 1n << 42n,
	SEND_VOICE_MESSAGES: 1n << 46n,
	SEND_POLLS: 1n << 49n,
	BYPASS_SLOWMODE: 1n << 52n,
} as const;

// bitmask of all permission bits
const ALL = (1n << 53n) - 1n;

/** default permissions granted to `@everyone` in a new guild */
export const DEFAULT_PERMISSIONS =
	Permission.CREATE_INSTANT_INVITE |
	Permission.ADD_REACTIONS |
	Permission.VIEW_CHANNEL |
	Permission.SEND_MESSAGES |
	Permission.EMBED_LINKS |
	Permission.ATTACH_FILES |
	Permission.READ_MESSAGE_HISTORY |
	Permission.USE_EXTERNAL_EMOJIS |
	Permission.CONNECT |
	Permission.SPEAK |
	Permission.STREAM |
	Permission.USE_VOICE_ACTIVITY |
	Permission.USE_APPLICATION_COMMANDS |
	Permission.REQUEST_TO_SPEAK |
	Permission.USE_EXTERNAL_STICKERS |
	Permission.USE_ACTIVITIES |
	Permission.USE_SOUNDBOARD |
	Permission.SEND_VOICE_MESSAGES |
	Permission.SEND_POLLS |
	Permission.CREATE_PRIVATE_THREADS |
	Permission.CHANGE_NICKNAME |
	Permission.CREATE_PUBLIC_THREADS |
	Permission.SEND_MESSAGES_IN_THREADS;

/**
 * computes a member's effective permissions in a guild or non-thread channel.
 *
 * @param guild server
 * @param userId member's user ID
 * @param channel optional non-thread channel for overwrite evaluation
 * @returns effective permission bitmask
 */
export const permissionsOf = (guild: Guild, userId: string, channel?: Channel): bigint => {
	const member = guild.members.get(userId);
	if (!member) {
		return 0n;
	}
	if (guild.properties.owner_id === userId) {
		return ALL;
	}
	let allowed = 0n;
	for (const role of guild.roles) {
		if (role.id === guild.id || member.roles.includes(role.id)) {
			allowed |= BigInt(role.permissions);
		}
	}
	if (allowed & Permission.ADMINISTRATOR) {
		return ALL;
	}
	// members in timeout can only read
	const isTimedOut = Date.parse(member.communication_disabled_until ?? '') > Date.now();
	const left = isTimedOut ? Permission.VIEW_CHANNEL | Permission.READ_MESSAGE_HISTORY : ALL;
	if (!channel) {
		return allowed & left;
	}

	const overwrites = channel.permission_overwrites ?? [];
	const apply = (matching: typeof overwrites) => {
		for (const { deny } of matching) {
			allowed &= ~BigInt(deny);
		}
		for (const { allow } of matching) {
			allowed |= BigInt(allow);
		}
	};
	apply(overwrites.filter((o) => o.id === guild.id));
	apply(overwrites.filter((o) => o.type === 0 && o.id !== guild.id && member.roles.includes(o.id)));
	apply(overwrites.filter((o) => o.type === 1 && o.id === userId));
	return allowed & Permission.VIEW_CHANNEL ? allowed & left : 0n;
};
