// the world a fresh fake Discord starts with. IDs are fixed, so tests can name what they need

import { AttachmentFlag, SCAN_VERSION } from './media.ts';
import { DEFAULT_PERMISSIONS, Permission } from './permissions.ts';
import { dismissNotices } from './proto.ts';
import {
	type Attachment,
	type Channel,
	ChannelType,
	type Message,
	type Overwrite,
	type Relationship,
} from './types.ts';
import { World } from './world.ts';

const BASE = 1400000000000000000n;

/**
 * builds a fixed seed snowflake offset from `BASE` (higher numbers are newer; runtime IDs are newer still).
 *
 * @param n seed offset
 * @returns numeric snowflake string
 */
export const id = (n: number): string => String(BASE + BigInt(n));

const STAMP = '2026-01-01T00:00:00.000000+00:00';
const { VIEW_CHANNEL: VIEW, SEND_MESSAGES: SEND, READ_MESSAGE_HISTORY: HISTORY } = Permission;

export const ME = id(1);
export const ALICE = id(2);
export const BOB = id(3);
export const CAROL = id(4);
/** shares a server with ME but no DM, so ME's client has to ask who they are */
export const STRANGER = id(5);
/** the second account the sandbox signs in */
export const ALT = id(6);
export const ROBOT = id(7);

/** ME's server. ALT isn't in it */
export const GUILD = id(1000);
export const MODS = id(1100);
export const TEXT_CATEGORY = id(1001);
export const GENERAL = id(1002);
export const HIDDEN = id(1003);
export const MOD_ONLY = id(1004);
export const MEMBER_ONLY = id(1005);
export const NO_HISTORY = id(1006);
export const FORUM = id(1007);
export const VOICE = id(1008);
export const HIDDEN_CATEGORY = id(1009);
export const ORPHAN = id(1010);
export const THREAD = id(1011);
export const HIDDEN_THREAD = id(1012);
export const POST = id(1013);
export const SOLVED_TAG = id(1200);

/** a server of ME's where nothing can be seen */
export const OTHER_GUILD = id(2000);

/** ALT's server. ME isn't in it */
export const ALT_GUILD = id(4000);
export const ALT_CHANNEL = id(4001);

/** a server with everyone in it */
export const SHARED_GUILD = id(5000);
export const SQUARE = id(5001);
/** only ALT and the server's owner, ALICE, can see it */
export const ALT_ONLY = id(5002);
export const SHARED_VOICE = id(5003);
/** age-restricted channels */
export const ADULTS = id(5004);
export const ADULTS_VOICE = id(5005);
/** only ALICE can write there */
export const READ_ONLY = id(5006);
/** one message per minute */
export const SLOW = id(5007);
/** marked as holding spoilers */
export const SPOILERS = id(5008);
/** in SQUARE */
export const LOCKED_THREAD = id(5009);

/** an age-restricted server with everyone in it */
export const ADULT_GUILD = id(6000);
export const ADULT_CHANNEL = id(6001);

/** ME and ALICE */
export const DM = id(3001);
/** ME, ALICE and BOB */
export const GROUP = id(3002);
/** ME, BOB and CAROL */
export const UNNAMED_GROUP = id(3003);
/** ALT and BOB */
export const ALT_DM = id(3101);
/** ME and ALT */
export const BETWEEN = id(3201);

export const MEDIA_MESSAGE = id(9003);

/** what lets an account use Phoenix. without it, the client stops at a screen that says "No Access" */
export const PHOENIX_ACCESS = '2026-12-phoenix-app-access-desktop';

const overwrite = (target: string, type: 0 | 1, allow: bigint, deny: bigint): Overwrite => ({
	id: target,
	type,
	allow: String(allow),
	deny: String(deny),
});

const friend = (nickname: string | null = null): Relationship => ({
	type: 1,
	nickname,
	since: STAMP,
	user_ignored: false,
});

const attachment = (n: number, filename: string, type: string, about: object = {}): Attachment => ({
	id: String(n),
	filename,
	size: 2048,
	url: `https://cdn.discordapp.com/attachments/1/2/${filename}?ex=ffffffff&is=1&hm=1`,
	proxy_url: `https://media.discordapp.net/attachments/1/2/${filename}?ex=ffffffff&is=1&hm=1`,
	content_type: type,
	...about,
});

/**
 * creates a fresh seeded mock world with all test accounts, guilds, channels, and messages.
 *
 * @returns initialized world
 */
export const makeWorld = (): World => {
	const world = new World();

	// #region people

	// accounts get tokens in this order
	world.addUser(ME, 'me', { global_name: 'Me' });
	world.addUser(ALT, 'alt', { global_name: 'Alt' });
	world.addUser(ALICE, 'alice', {
		global_name: 'Alice',
		bio: 'i like birds\nand bees',
		pronouns: 'they/them',
	});
	world.addUser(BOB, 'bob');
	world.addUser(CAROL, 'carol', { global_name: 'Carol' });
	world.addUser(STRANGER, 'stranger');
	world.addUser(ROBOT, 'robot', { global_name: 'Robot', bot: true });

	const me = world.accounts.get(ME)!;
	const alt = world.accounts.get(ALT)!;
	const alice = world.accounts.get(ALICE)!;
	const bob = world.accounts.get(BOB)!;

	alice.status = 'online';
	alice.activities = [{ id: 'custom', type: 4, name: 'Custom Status', state: 'birdwatching', created_at: 0 }];
	bob.status = 'idle';

	me.relationships.set(ALICE, friend('Al'));
	alice.relationships.set(ME, friend());
	me.relationships.set(BOB, { ...friend(), type: 2 });
	me.relationships.set(CAROL, { ...friend(), type: 0, user_ignored: true });
	me.relationships.set(ALT, friend());
	alt.relationships.set(ME, friend());
	for (const account of world.accounts.values()) {
		account.settings.set(1, dismissNotices());
		account.experiments.set(PHOENIX_ACCESS, 1);
	}

	// #endregion

	// #region servers

	const other = world.addGuild(OTHER_GUILD, 'zebra', ALICE, 0n);
	world.addMember(other, ME, { joined_at: STAMP });
	world.addMember(other, ALICE, { joined_at: STAMP });

	const guild = world.addGuild(GUILD, 'Aviary', ALICE, DEFAULT_PERMISSIONS, {
		description: 'birds',
		premium_tier: 1,
		premium_subscription_count: 2,
		rules_channel_id: GENERAL,
	});
	guild.roles.push(world.makeRole(MODS, 'mods', 1, 0n, { hoist: true, mentionable: true }));
	world.addMember(guild, ME, { roles: [MODS], joined_at: STAMP });
	world.addMember(guild, ALICE, { nick: 'Ali', joined_at: STAMP });
	world.addMember(guild, BOB, { joined_at: STAMP });
	world.addMember(guild, STRANGER, { joined_at: STAMP });
	world.addMember(guild, ROBOT, { joined_at: STAMP });

	const everyone = overwrite(GUILD, 0, 0n, VIEW);
	const inText = { parent_id: TEXT_CATEGORY };
	world.addChannel(GUILD, ChannelType.CATEGORY, 'Text', { id: TEXT_CATEGORY });
	const general = world.addChannel(GUILD, ChannelType.TEXT, 'general', {
		...inText,
		id: GENERAL,
		position: 1,
		topic: 'anything\ngoes',
	});
	world.addChannel(GUILD, ChannelType.VOICE, 'lounge', { ...inText, id: VOICE });
	const hidden = world.addChannel(GUILD, ChannelType.TEXT, 'hidden', {
		...inText,
		id: HIDDEN,
		position: 2,
		permission_overwrites: [everyone],
	});
	world.addChannel(GUILD, ChannelType.TEXT, 'mod-only', {
		...inText,
		id: MOD_ONLY,
		position: 3,
		permission_overwrites: [everyone, overwrite(MODS, 0, VIEW, 0n)],
	});
	world.addChannel(GUILD, ChannelType.TEXT, 'member-only', {
		...inText,
		id: MEMBER_ONLY,
		position: 4,
		nsfw: true,
		permission_overwrites: [everyone, overwrite(ME, 1, VIEW, 0n)],
	});
	world.addChannel(GUILD, ChannelType.TEXT, 'no-history', {
		...inText,
		id: NO_HISTORY,
		position: 5,
		permission_overwrites: [overwrite(GUILD, 0, 0n, HISTORY)],
	});
	const forum = world.addChannel(GUILD, ChannelType.FORUM, 'forum', {
		...inText,
		id: FORUM,
		position: 6,
		available_tags: [{ id: SOLVED_TAG, name: 'solved', moderated: false, emoji_id: null, emoji_name: null }],
	});
	world.addChannel(GUILD, ChannelType.CATEGORY, 'Staff', {
		id: HIDDEN_CATEGORY,
		position: 1,
		permission_overwrites: [everyone],
	});
	world.addChannel(GUILD, ChannelType.NEWS, 'news', { id: ORPHAN, parent_id: HIDDEN_CATEGORY });

	const threadAbout = (joined: string[], archived = false): Partial<Channel> => ({
		threadMembers: joined.map((user_id) => ({ user_id, join_timestamp: STAMP })),
		thread_metadata: {
			archived,
			locked: false,
			auto_archive_duration: 1440,
			archive_timestamp: STAMP,
			create_timestamp: STAMP,
		},
	});
	const thread = world.addThread(general, 'side talk', ALICE, { id: THREAD, ...threadAbout([ALICE, ME]) });
	world.addThread(hidden, 'secret talk', ALICE, { id: HIDDEN_THREAD, ...threadAbout([ALICE]) });
	const post = world.addThread(forum, 'a post', ALICE, {
		id: POST,
		applied_tags: [SOLVED_TAG],
		...threadAbout([ALICE, ME]),
	});
	for (let n = 0; n < 26; n++) {
		world.addThread(general, `old ${n + 1}`, n === 0 ? STRANGER : ALICE, {
			id: id(1300 + n),
			...threadAbout([ALICE], true),
		});
	}

	const altGuild = world.addGuild(ALT_GUILD, 'Burrow', ALT, DEFAULT_PERMISSIONS);
	world.addMember(altGuild, ALT, { joined_at: STAMP });
	const dirt = world.addChannel(ALT_GUILD, ChannelType.TEXT, 'dirt', { id: ALT_CHANNEL });

	const shared = world.addGuild(SHARED_GUILD, 'Commons', ALICE, DEFAULT_PERMISSIONS);
	for (const userId of world.users.keys()) {
		world.addMember(shared, userId, { joined_at: STAMP });
	}
	const square = world.addChannel(SHARED_GUILD, ChannelType.TEXT, 'square', { id: SQUARE });
	world.addChannel(SHARED_GUILD, ChannelType.TEXT, 'alt-only', {
		id: ALT_ONLY,
		position: 1,
		permission_overwrites: [overwrite(SHARED_GUILD, 0, 0n, VIEW), overwrite(ALT, 1, VIEW | SEND, 0n)],
	});
	world.addChannel(SHARED_GUILD, ChannelType.VOICE, 'porch', { id: SHARED_VOICE });
	const adults = world.addChannel(SHARED_GUILD, ChannelType.TEXT, 'adults', {
		id: ADULTS,
		position: 2,
		nsfw: true,
	});
	world.addChannel(SHARED_GUILD, ChannelType.VOICE, 'adults-voice', {
		id: ADULTS_VOICE,
		position: 1,
		nsfw: true,
	});
	const readOnly = world.addChannel(SHARED_GUILD, ChannelType.TEXT, 'read-only', {
		id: READ_ONLY,
		position: 3,
		permission_overwrites: [overwrite(SHARED_GUILD, 0, 0n, SEND)],
	});
	const slow = world.addChannel(SHARED_GUILD, ChannelType.TEXT, 'slow', {
		id: SLOW,
		position: 4,
		rate_limit_per_user: 60,
	});
	const spoilers = world.addChannel(SHARED_GUILD, ChannelType.TEXT, 'spoilers', {
		id: SPOILERS,
		position: 5,
		flags: 1 << 21,
	});
	const locked = world.addThread(square, 'locked talk', ALICE, {
		id: LOCKED_THREAD,
		...threadAbout([ALICE, ME]),
	});
	locked.thread_metadata!.locked = true;

	const adultGuild = world.addGuild(ADULT_GUILD, 'Nightjar', ALICE, DEFAULT_PERMISSIONS, {
		nsfw: true,
		nsfw_level: 3,
		// Phoenix goes by this one when it asks people whether they want in
		owner_configured_content_level: 3,
	});
	for (const userId of world.users.keys()) {
		world.addMember(adultGuild, userId, { joined_at: STAMP });
	}
	const roost = world.addChannel(ADULT_GUILD, ChannelType.TEXT, 'roost', { id: ADULT_CHANNEL });

	// #endregion

	// #region DMs

	const dm = world.addDm([ME, ALICE], { id: DM });
	const trio = world.addDm([ME, ALICE, BOB], { id: GROUP, name: 'trio', owner_id: ALICE, icon: null });
	const unnamed = world.addDm([ME, BOB, CAROL], { id: UNNAMED_GROUP, name: null, owner_id: BOB, icon: null });
	const altDm = world.addDm([ALT, BOB], { id: ALT_DM });
	const between = world.addDm([ME, ALT], { id: BETWEEN });

	// #endregion

	// #region messages

	const say = (channel: Channel, n: number, author: string, content: string, about: Partial<Message> = {}) =>
		world.addMessage(channel, author, content, {
			id: id(n),
			timestamp: '2026-12-01T10:00:00.000000+00:00',
			...about,
		});

	say(
		general,
		9001,
		ALICE,
		`hello <@${BOB}> and <@&${MODS}> in <#${GENERAL}>, not <#${VOICE}> <:wave:77> 🐦`,
		{
			mentions: [BOB],
			mention_roles: [MODS],
		},
	);
	say(general, 9002, BOB, 'line one\nline two', {
		type: 19,
		edited_timestamp: '2026-12-01T10:03:00.000000+00:00',
		message_reference: { channel_id: GENERAL, message_id: id(9001), guild_id: GUILD },
		embeds: [
			{
				type: 'rich',
				title: 'Docs',
				description: `an embed for <@${CAROL}>`,
				fields: [{ name: 'k', value: 'v' }],
			},
		],
		reactions: [{ emoji: { id: null, name: '👍' }, users: [ALICE, STRANGER] }],
	});
	const proxied = 'https://media.discordapp.net/attachments/1/2';
	say(general, 9003, CAROL, '', {
		attachments: [
			attachment(11, 'cat.png', 'image/png', { width: 4000, height: 2000 }),
			attachment(12, '../clip?.mp4', 'video/mp4', {
				width: 10,
				height: 10,
				url: 'https://cdn.discordapp.com/attachments/1/2/clip.mp4?ex=ffffffff',
			}),
			attachment(13, 'notes.txt', 'text/plain'),
		],
		embeds: [
			{
				type: 'image',
				url: 'https://example.com/a',
				image: {
					url: 'https://example.com/a.png',
					proxy_url: 'https://images-ext-1.discordapp.net/external/x/https/example.com/a.png',
					width: 10,
					height: 10,
				},
			},
			{
				type: 'image',
				title: 'foreign',
				image: { url: 'https://example.com/b.png', proxy_url: 'https://example.com/b.png' },
			},
			{
				type: 'image',
				title: 'redirect',
				image: { url: 'https://example.com/c.png', proxy_url: `${proxied}/redirect.png` },
			},
			{
				type: 'image',
				title: 'html',
				image: { url: 'https://example.com/d.png', proxy_url: `${proxied}/html.png` },
			},
		],
		sticker_items: [
			{ id: '8', name: 'bonk', format_type: 1 },
			{ id: '9', name: 'dance', format_type: 3 },
		],
	});
	say(general, 9004, STRANGER, '', {
		message_reference: { type: 1, channel_id: SQUARE, message_id: '43', guild_id: SHARED_GUILD },
		message_snapshots: [
			{
				message: {
					type: 0,
					content: 'forwarded text',
					embeds: [],
					attachments: [],
					timestamp: STAMP,
					edited_timestamp: null,
					flags: 0,
					mentions: [],
					mention_roles: [],
				},
			},
		],
	});
	say(general, 9005, ALICE, '', { type: 7 });

	say(thread, 9100, ALICE, 'a message in a thread');
	say(post, 1013, ALICE, 'the starter message');
	say(post, 9101, ALICE, 'a comment');

	for (let n = 0; n < 70; n++) {
		say(dm, 9231 + n, ALICE, `dm ${n + 1}`);
	}
	say(trio, 9200, ALICE, 'three of us');
	say(unnamed, 9110, BOB, 'no name');
	say(dirt, 9401, ALT, 'digging');
	say(altDm, 9402, BOB, 'hi alt');
	say(square, 9501, ALICE, 'welcome, everyone');
	say(adults, 9503, ALICE, 'for adults');
	say(readOnly, 9504, ALICE, 'an announcement');
	say(slow, 9505, ALICE, 'take it slow');
	say(spoilers, 9506, ALICE, 'the bird did it');
	say(locked, 9507, ALICE, 'and that was that');
	say(roost, 9508, ALICE, 'good night');
	const flagged = (n: number, name: string, flags: number) =>
		attachment(n, name, 'image/png', { width: 400, height: 300, flags, content_scan_version: SCAN_VERSION });
	say(square, 9509, ALICE, 'some ||hidden|| words', {
		attachments: [
			flagged(21, 'SPOILER_egg.png', AttachmentFlag.SPOILER),
			flagged(22, 'explicit.png', AttachmentFlag.EXPLICIT),
			flagged(23, 'gore.png', AttachmentFlag.GORE),
		],
	});
	say(between, 9502, ALT, 'hi from your other account');

	// #endregion

	for (const account of world.accounts.values()) {
		world.readEverything(account);
	}
	return world;
};
