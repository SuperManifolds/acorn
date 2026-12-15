// everything the fake Discord remembers, in memory, and how each account sees it

import { murmur3 } from './hash.ts';
import { byAge, isOlder, newId, timestamp } from './ids.ts';
import { Permission, permissionsOf } from './permissions.ts';
import {
	type Account,
	type Age,
	type Channel,
	ChannelType,
	type Emoji,
	type Guild,
	type Invite,
	type Member,
	type Message,
	type ReadState,
	type Role,
	type Upload,
	type User,
	type VoiceState,
} from './types.ts';

const NEVER = '1970-01-01T00:00:00.000000+00:00';
// placeholder name/topic Discord sends for obfuscated hidden channels
const HIDDEN_NAME = '___hidden___';
const OBFUSCATED = 1 << 17;

// `READY`/`/users/@me` age fields by account age class
const AGES: Record<Age, { nsfw_allowed: boolean | null; age_verification_status: number }> = {
	adult: { nsfw_allowed: true, age_verification_status: 3 },
	teen: { nsfw_allowed: false, age_verification_status: 2 },
	unknown: { nsfw_allowed: null, age_verification_status: 1 },
};

/** delivers a gateway event to a single account */
export type Deliver = (account: Account, event: string, data: object) => void;

/**
 * checks whether `channel` is a thread or forum post.
 *
 * @param channel channel to check
 * @returns whether its type is a thread type
 */
export const isThread = (channel: Channel): boolean =>
	channel.type === ChannelType.NEWS_THREAD ||
	channel.type === ChannelType.PUBLIC_THREAD ||
	channel.type === ChannelType.PRIVATE_THREAD;

/**
 * checks whether `channel` is a DM or group DM.
 *
 * @param channel channel to check
 * @returns whether its type is `DM` or `GROUP_DM`
 */
export const isPrivate = (channel: Channel): boolean =>
	channel.type === ChannelType.DM || channel.type === ChannelType.GROUP_DM;

/**
 * compares two emojis by custom ID, or by Unicode name if built-in.
 *
 * @param a first emoji
 * @param b second emoji
 * @returns whether they represent the same emoji
 */
export const sameEmoji = (a: Emoji, b: Emoji): boolean => (a.id ? a.id === b.id : !b.id && a.name === b.name);

/** in-memory mock Discord state and wire serializers */
export class World {
	readonly users = new Map<string, User>();
	/** by user ID */
	readonly accounts = new Map<string, Account>();
	readonly guilds = new Map<string, Guild>();
	/** threads and DMs too */
	readonly channels = new Map<string, Channel>();
	/** by channel ID, from oldest to newest */
	readonly messages = new Map<string, Message[]>();
	/** by user ID */
	readonly voiceStates = new Map<string, VoiceState>();
	readonly invites = new Map<string, Invite>();
	/** uploaded files by the path they're served at */
	readonly uploads = new Map<string, Upload>();

	/** the gateway sets this. until then, events go nowhere */
	deliver: Deliver = () => {};

	// #region finding

	accountOf(token: string | undefined): Account | undefined {
		return this.accounts.values().find((account) => account.token === token);
	}

	accountNamed(label: string): Account | undefined {
		return this.accounts.values().find((account) => account.label === label);
	}

	guildsOf(userId: string): Guild[] {
		return [...this.guilds.values()].filter((guild) => guild.members.has(userId));
	}

	/** a server's channels, without its threads */
	channelsOf(guildId: string): Channel[] {
		return [...this.channels.values()].filter(
			(channel) => channel.guild_id === guildId && !isThread(channel),
		);
	}

	threadsOf(guildId: string): Channel[] {
		return [...this.channels.values()].filter((channel) => channel.guild_id === guildId && isThread(channel));
	}

	dmsOf(userId: string): Channel[] {
		return [...this.channels.values()].filter((channel) => channel.recipients?.includes(userId));
	}

	messagesIn(channelId: string): Message[] {
		let all = this.messages.get(channelId);
		if (!all) {
			this.messages.set(channelId, (all = []));
		}
		return all;
	}

	findMessage(channelId: string | undefined, messageId: string | undefined): Message | undefined {
		return this.messages.get(channelId ?? '')?.find((message) => message.id === messageId);
	}

	/**
	 * computes effective permissions for `userId` in `channel` (DM participants get all permissions).
	 *
	 * @param channel target channel, thread, or DM
	 * @param userId user ID
	 * @returns effective permission bitmask
	 */
	permissionsIn(channel: Channel, userId: string): bigint {
		if (isPrivate(channel)) {
			return channel.recipients!.includes(userId) ? (1n << 53n) - 1n : 0n;
		}
		const guild = this.guilds.get(channel.guild_id!);
		const holder = isThread(channel) ? this.channels.get(channel.parent_id!) : channel;
		if (!guild || !holder) {
			return 0n;
		}
		const allowed = permissionsOf(guild, userId, holder);
		if (
			channel.type === ChannelType.PRIVATE_THREAD &&
			!(allowed & Permission.MANAGE_THREADS) &&
			!channel.threadMembers?.some((member) => member.user_id === userId)
		) {
			return 0n;
		}
		return allowed;
	}

	canView(channel: Channel, userId: string): boolean {
		return (this.permissionsIn(channel, userId) & Permission.VIEW_CHANNEL) !== 0n;
	}

	/**
	 * checks whether `channel` (or its parent channel or guild) is age-restricted.
	 *
	 * @param channel channel or thread
	 * @returns whether the channel is age-restricted
	 */
	isAgeRestricted(channel: Channel): boolean {
		const holder = isThread(channel) ? this.channels.get(channel.parent_id!) : channel;
		const server = this.guilds.get(channel.guild_id ?? '')?.properties;
		const isRestricted = (level: unknown) => level === 1 || level === 3;
		return (
			holder?.nsfw === true ||
			isRestricted(server?.nsfw_level) ||
			isRestricted(server?.owner_configured_content_level)
		);
	}

	isBlocked(byUserId: string, userId: string): boolean {
		return this.accounts.get(byUserId)?.relationships.get(userId)?.type === 2;
	}

	// #endregion

	// #region who gets an event

	viewersOf(channel: Channel): Account[] {
		return [...this.accounts.values()].filter((account) => this.canView(channel, account.user.id));
	}

	membersOf(guild: Guild): Account[] {
		return [...this.accounts.values()].filter((account) => guild.members.has(account.user.id));
	}

	/**
	 * lists accounts that receive presence updates for `userId` (self, friends, and guild peers).
	 *
	 * @param userId target user ID
	 * @returns watching accounts
	 */
	watchersOf(userId: string): Account[] {
		const guilds = this.guildsOf(userId);
		return [...this.accounts.values()].filter(
			(account) =>
				account.user.id === userId ||
				account.relationships.get(userId)?.type === 1 ||
				guilds.some((guild) => guild.members.has(account.user.id)),
		);
	}

	/**
	 * dispatches a gateway event to each account in `to`.
	 *
	 * @param event gateway event name
	 * @param to recipient accounts
	 * @param data shared event payload, or a builder called per recipient
	 */
	publish(event: string, to: Iterable<Account>, data: object | ((account: Account) => object)): void {
		for (const account of to) {
			this.deliver(account, event, typeof data === 'function' ? data(account) : data);
		}
	}

	// #endregion

	// #region what clients see

	showUser(userId: string): Record<string, unknown> {
		const user = this.users.get(userId);
		return {
			id: userId,
			username: user?.username ?? 'deleted_user',
			discriminator: '0',
			global_name: user?.global_name ?? null,
			avatar: user?.avatar ?? null,
			avatar_decoration_data: null,
			collectibles: null,
			display_name_styles: null,
			primary_guild: null,
			clan: null,
			bot: user?.bot ?? false,
			flags: 0,
			public_flags: 0,
			banner: null,
			banner_color: null,
			accent_color: null,
		};
	}

	/** the signed-in user, as `GET /users/@me` and READY have it */
	showSelf(account: Account): Record<string, unknown> {
		return {
			...this.showUser(account.user.id),
			bio: account.user.bio,
			pronouns: account.user.pronouns,
			email: account.email,
			verified: true,
			phone: null,
			mfa_enabled: false,
			...AGES[account.age],
			premium: false,
			premium_type: 0,
			purchased_flags: 0,
			locale: 'en-US',
			authenticator_types: [],
			linked_users: [],
			desktop: true,
			mobile: false,
		};
	}

	showMember(member: Member): Record<string, unknown> {
		const { user_id, ...rest } = member;
		return {
			...rest,
			banner: null,
			avatar_decoration_data: null,
			collectibles: null,
			user: this.showUser(user_id),
		};
	}

	showPresence(userId: string): {
		status: string;
		activities: object[];
		client_status: object;
		user: { id: string };
	} {
		const account = this.accounts.get(userId);
		const status = !account || account.status === 'invisible' ? 'offline' : account.status;
		const online = status !== 'offline';
		return {
			user: { id: userId },
			status,
			activities: online ? account!.activities : [],
			client_status: online ? { desktop: status } : {},
		};
	}

	/**
	 * serializes a channel from `userId`'s perspective (obfuscating hidden guild channels).
	 *
	 * @param channel channel, thread, or DM
	 * @param userId viewer's user ID
	 * @param dedupe when true, emit `recipient_ids` instead of full `recipients` (as in `READY`)
	 * @returns API/gateway channel object
	 */
	showChannel(channel: Channel, userId: string, dedupe = false): Record<string, unknown> {
		const { recipients, threadMembers, ...shown } = channel;
		if (recipients) {
			const others = recipients.filter((id) => id !== userId);
			return dedupe
				? { ...shown, recipient_ids: others }
				: { ...shown, recipients: others.map((id) => this.showUser(id)) };
		}
		if (threadMembers) {
			const joined = threadMembers.find((member) => member.user_id === userId);
			return {
				...shown,
				member_count: threadMembers.length,
				member_ids_preview: threadMembers.map((member) => member.user_id).slice(0, 8),
				...(joined && {
					member: { ...joined, id: channel.id, flags: 1, muted: false, mute_config: null },
				}),
			};
		}
		if (!this.canView(channel, userId)) {
			return {
				...shown,
				name: HIDDEN_NAME,
				topic: channel.topic == null ? null : HIDDEN_NAME,
				flags: channel.flags | OBFUSCATED,
			};
		}
		return shown;
	}

	showMessage(message: Message, userId: string, nested = false): Record<string, unknown> {
		const { author_id, pinned_at, mentions, reactions, sticker_items, ...shown } = message;
		const reference = message.message_reference;
		const referenced =
			reference && !reference.type ? this.findMessage(reference.channel_id, reference.message_id) : undefined;
		// a forum post's first message shares its ID too, but it's already in the thread
		const thread = message.id === message.channel_id ? undefined : this.channels.get(message.id);
		return {
			...shown,
			author: this.showUser(author_id),
			mentions: mentions.map((id) => this.showUser(id)),
			pinned: pinned_at !== null,
			...(sticker_items.length && { sticker_items }),
			...(reactions.length && {
				reactions: reactions.map(({ emoji, users }) => ({
					emoji,
					count: users.length,
					count_details: { burst: 0, normal: users.length },
					burst_colors: [],
					me: users.includes(userId),
					me_burst: false,
					burst_me: false,
					burst_count: 0,
				})),
			}),
			...(message.type === 19 &&
				!nested && { referenced_message: referenced ? this.showMessage(referenced, userId, true) : null }),
			...(thread && isThread(thread) && !nested && { thread: this.showChannel(thread, userId) }),
		};
	}

	/** a server as the gateway has it */
	showGuild(guild: Guild, account: Account): Record<string, unknown> {
		const userId = account.user.id;
		return {
			id: guild.id,
			joined_at: guild.members.get(userId)?.joined_at ?? timestamp(),
			large: false,
			lazy: true,
			data_mode: 'full',
			version: account.version,
			member_count: guild.members.size,
			premium_subscription_count: guild.properties.premium_subscription_count ?? 0,
			properties: guild.properties,
			roles: guild.roles,
			emojis: guild.emojis,
			stickers: guild.stickers,
			channels: this.channelsOf(guild.id).map((channel) => this.showChannel(channel, userId)),
			threads: this.threadsOf(guild.id)
				.filter((thread) => !thread.thread_metadata!.archived && this.canView(thread, userId))
				.map((thread) => this.showChannel(thread, userId)),
			stage_instances: [],
			guild_scheduled_events: [],
		};
	}

	/** a server as REST has it */
	showGuildOverRest(guild: Guild): Record<string, unknown> {
		return { ...guild.properties, roles: guild.roles, emojis: guild.emojis, stickers: guild.stickers };
	}

	showRelationship(account: Account, userId: string): Record<string, unknown> {
		const relationship = account.relationships.get(userId)!;
		return { id: userId, user_id: userId, is_spam_request: false, stranger_request: false, ...relationship };
	}

	showReadState(channelId: string, state: ReadState): Record<string, unknown> {
		return { id: channelId, read_state_type: 0, ...state };
	}

	showVoiceState(state: VoiceState): Record<string, unknown> {
		const member = state.guild_id && this.guilds.get(state.guild_id)?.members.get(state.user_id);
		return {
			...state,
			...(member && { member: this.showMember(member) }),
			deaf: false,
			mute: false,
			self_stream: false,
			suppress: false,
			request_to_speak_timestamp: null,
		};
	}

	showInvite(invite: Invite): Record<string, unknown> {
		const guild = this.guilds.get(invite.guild_id)!;
		const channel = this.channels.get(invite.channel_id)!;
		const { properties } = guild;
		const online = [...guild.members.keys()].filter((id) => this.showPresence(id).status !== 'offline');
		return {
			type: 0,
			code: invite.code,
			inviter: this.showUser(invite.inviter_id),
			expires_at: invite.max_age
				? timestamp(new Date(Date.parse(invite.created_at) + invite.max_age * 1000))
				: null,
			flags: 0,
			guild_id: guild.id,
			guild: {
				id: guild.id,
				name: properties.name,
				icon: properties.icon,
				splash: null,
				banner: null,
				description: properties.description ?? null,
				features: properties.features ?? [],
				verification_level: 0,
				vanity_url_code: null,
				nsfw_level: 0,
				nsfw: false,
				premium_subscription_count: 0,
			},
			channel: { id: channel.id, type: channel.type, name: channel.name },
			profile: {
				id: guild.id,
				name: properties.name,
				icon_hash: properties.icon,
				member_count: guild.members.size,
				online_count: online.length,
				description: properties.description ?? null,
				brand_color_primary: null,
				banner_hash: null,
				game_application_ids: [],
				game_activity: {},
				tag: null,
				badge: 0,
				badge_color_primary: null,
				badge_color_secondary: null,
				badge_hash: null,
				traits: [],
				features: [],
				visibility: 0,
				custom_banner_hash: null,
			},
			approximate_member_count: guild.members.size,
			approximate_presence_count: online.length,
		};
	}

	/**
	 * computes the member-list ID for `channel`, matching the client's MurmurHash3 formula.
	 *
	 * @param channel guild channel or thread
	 * @returns `'everyone'` or hashed overwrite list ID
	 */
	memberListId(channel: Channel): string {
		const view = Permission.VIEW_CHANNEL;
		const guild = this.guilds.get(channel.guild_id!)!;
		const holder = isThread(channel) ? this.channels.get(channel.parent_id!)! : channel;
		const overwrites = holder.permission_overwrites ?? [];
		const everyone = guild.roles.find((role) => role.id === guild.id)!;
		const denies = overwrites.some((o) => BigInt(o.deny) & view);
		if (!denies && BigInt(everyone.permissions) & view) {
			return 'everyone';
		}
		const parts = overwrites.flatMap((o) => {
			if (BigInt(o.allow) & view) {
				return [`allow:${o.id}`];
			}
			return BigInt(o.deny) & view ? [`deny:${o.id}`] : [];
		});
		return String(murmur3(parts.toSorted().join(',')));
	}

	/**
	 * builds grouped member-list rows for `channel` (hoisted roles by position, then online and offline).
	 *
	 * @param channel guild channel or thread
	 * @returns group summaries, flattened list rows, and online member count
	 */
	memberList(channel: Channel): { groups: { id: string; count: number }[]; rows: object[]; online: number } {
		const guild = this.guilds.get(channel.guild_id!)!;
		const hoisted = guild.roles.filter((role) => role.hoist).toSorted((a, b) => b.position - a.position);
		const groups = new Map<string, Member[]>();
		for (const { id } of [...hoisted, { id: 'online' }, { id: 'offline' }]) {
			groups.set(id, []);
		}
		for (const member of guild.members.values()) {
			if (this.canView(channel, member.user_id)) {
				const online = this.showPresence(member.user_id).status !== 'offline';
				const role = hoisted.find((r) => member.roles.includes(r.id));
				groups.get(online ? (role?.id ?? 'online') : 'offline')!.push(member);
			}
		}
		const nameOf = (member: Member) => {
			const user = this.users.get(member.user_id);
			return (member.nick ?? user?.global_name ?? user?.username ?? '').toLowerCase();
		};
		const filled = [...groups].filter(([, members]) => members.length);
		return {
			groups: filled.map(([id, members]) => ({ id, count: members.length })),
			rows: filled.flatMap(([id, members]) => [
				{ group: { id, count: members.length } },
				...members
					.toSorted((a, b) => nameOf(a).localeCompare(nameOf(b)))
					.map((member) => ({
						member: { ...this.showMember(member), presence: this.showPresence(member.user_id) },
					})),
			]),
			online: filled.reduce((sum, [id, members]) => (id === 'offline' ? sum : sum + members.length), 0),
		};
	}

	// #endregion

	// #region changing

	/**
	 * adds a user and, unless `bot` is true, creates a signable account for them.
	 *
	 * @param id user ID
	 * @param username username and account label
	 * @param about optional user field overrides
	 * @returns created user
	 */
	addUser(id: string, username: string, about: Partial<User> = {}): User {
		const user: User = {
			id,
			username,
			global_name: null,
			avatar: null,
			bot: false,
			bio: '',
			pronouns: '',
			...about,
		};
		this.users.set(id, user);
		if (!user.bot) {
			this.accounts.set(id, {
				label: username,
				// tokens start with the user's ID, and the rest mustn't look like a real one
				token: `${btoa(id).replaceAll('=', '')}.mock.${String(this.accounts.size).padStart(38, '0')}`,
				user,
				email: `${username}@mock.invalid`,
				age: 'adult',
				status: 'offline',
				activities: [],
				relationships: new Map(),
				readStates: new Map(),
				guildSettings: new Map(),
				settings: new Map(),
				notes: new Map(),
				closedDms: new Set(),
				experiments: new Map(),
				sentAt: new Map(),
				savedMessages: [],
				version: 1,
			});
		}
		return user;
	}

	addMember(guild: Guild, userId: string, about: Partial<Member> = {}): Member {
		const member: Member = {
			user_id: userId,
			nick: null,
			avatar: null,
			roles: [],
			joined_at: timestamp(),
			premium_since: null,
			communication_disabled_until: null,
			deaf: false,
			mute: false,
			pending: false,
			flags: 0,
			...about,
		};
		guild.members.set(userId, member);
		return member;
	}

	makeRole(id: string, name: string, position: number, permissions: bigint, about: Partial<Role> = {}): Role {
		return {
			id,
			name,
			permissions: String(permissions),
			position,
			color: 0,
			colors: { primary_color: 0, secondary_color: null, tertiary_color: null },
			hoist: false,
			managed: false,
			mentionable: false,
			icon: null,
			unicode_emoji: null,
			flags: 0,
			...about,
		};
	}

	addGuild(id: string, name: string, ownerId: string, everyone: bigint, properties: object = {}): Guild {
		const guild: Guild = {
			id,
			properties: {
				id,
				name,
				icon: null,
				owner_id: ownerId,
				description: null,
				banner: null,
				splash: null,
				discovery_splash: null,
				home_header: null,
				afk_channel_id: null,
				afk_timeout: 300,
				system_channel_id: null,
				system_channel_flags: 0,
				rules_channel_id: null,
				public_updates_channel_id: null,
				safety_alerts_channel_id: null,
				verification_level: 0,
				default_message_notifications: 0,
				explicit_content_filter: 0,
				mfa_level: 0,
				nsfw: false,
				nsfw_level: 0,
				// Phoenix leaves out servers where this is null
				owner_configured_content_level: 0,
				premium_tier: 0,
				premium_progress_bar_enabled: false,
				premium_subscription_count: 0,
				features: [],
				preferred_locale: 'en-US',
				vanity_url_code: null,
				max_members: 500_000,
				max_video_channel_users: 25,
				max_stage_video_channel_users: 50,
				hub_type: null,
				application_id: null,
				incidents_data: null,
				...properties,
			},
			roles: [this.makeRole(id, '@everyone', 0, everyone)],
			emojis: [],
			stickers: [],
			members: new Map(),
			bans: new Map(),
		};
		this.guilds.set(id, guild);
		return guild;
	}

	addChannel(guildId: string, type: number, name: string, about: Partial<Channel> = {}): Channel {
		const channel: Channel = {
			id: newId(),
			guild_id: guildId,
			type,
			name,
			position: 0,
			permission_overwrites: [],
			parent_id: null,
			topic: null,
			nsfw: false,
			last_message_id: null,
			rate_limit_per_user: 0,
			flags: 0,
			...(type === ChannelType.VOICE && { bitrate: 64_000, user_limit: 0, rtc_region: null }),
			...(type === ChannelType.FORUM && {
				available_tags: [],
				default_reaction_emoji: null,
				default_sort_order: null,
				default_forum_layout: 0,
				template: '',
			}),
			...about,
		};
		this.channels.set(channel.id, channel);
		return channel;
	}

	addThread(parent: Channel, name: string, ownerId: string, about: Partial<Channel> = {}): Channel {
		const now = timestamp();
		const thread: Channel = {
			id: newId(),
			guild_id: parent.guild_id,
			parent_id: parent.id,
			type: parent.type === ChannelType.NEWS ? ChannelType.NEWS_THREAD : ChannelType.PUBLIC_THREAD,
			owner_id: ownerId,
			name,
			last_message_id: null,
			message_count: 0,
			total_message_sent: 0,
			rate_limit_per_user: 0,
			flags: 0,
			thread_metadata: {
				archived: false,
				locked: false,
				auto_archive_duration: 4320,
				archive_timestamp: now,
				create_timestamp: now,
			},
			threadMembers: [{ user_id: ownerId, join_timestamp: now }],
			...about,
		};
		this.channels.set(thread.id, thread);
		return thread;
	}

	addDm(recipients: string[], about: Partial<Channel> = {}): Channel {
		const channel: Channel = {
			id: newId(),
			type: recipients.length === 2 ? ChannelType.DM : ChannelType.GROUP_DM,
			recipients,
			last_message_id: null,
			flags: 0,
			...about,
		};
		this.channels.set(channel.id, channel);
		return channel;
	}

	/**
	 * stores a message in `channel` without dispatching gateway events.
	 *
	 * @param channel destination channel
	 * @param authorId author's user ID
	 * @param content message content
	 * @param about optional message field overrides
	 * @returns created message
	 */
	addMessage(channel: Channel, authorId: string, content: string, about: Partial<Message> = {}): Message {
		const message: Message = {
			id: newId(),
			channel_id: channel.id,
			author_id: authorId,
			type: 0,
			content,
			timestamp: timestamp(),
			edited_timestamp: null,
			tts: false,
			flags: 0,
			mention_everyone: false,
			mentions: [],
			mention_roles: [],
			attachments: [],
			embeds: [],
			components: [],
			sticker_items: [],
			reactions: [],
			pinned_at: null,
			...about,
		};
		const all = this.messagesIn(channel.id);
		all.push(message);
		all.sort((a, b) => byAge(a.id, b.id));
		channel.last_message_id = all.at(-1)!.id;
		// Discord leaves a post's opening message, which has the post's ID, out of the counts
		if (isThread(channel) && message.id !== channel.id) {
			channel.message_count = (channel.message_count as number) + 1;
			channel.total_message_sent = (channel.total_message_sent as number) + 1;
		}
		return message;
	}

	removeChannel(channel: Channel): void {
		for (const thread of this.channels.values().filter((c) => isThread(c) && c.parent_id === channel.id)) {
			this.removeChannel(thread);
		}
		this.channels.delete(channel.id);
		this.messages.delete(channel.id);
		for (const [code] of this.invites.entries().filter(([, invite]) => invite.channel_id === channel.id)) {
			this.invites.delete(code);
		}
	}

	readStateOf(account: Account, channel: Channel): ReadState {
		let state = account.readStates.get(channel.id);
		if (!state) {
			state = {
				last_message_id: '0',
				mention_count: 0,
				last_pin_timestamp: NEVER,
				flags: (channel.guild_id ? 1 : 0) | (isThread(channel) ? 2 : 0),
				last_viewed: null,
			};
			account.readStates.set(channel.id, state);
		}
		return state;
	}

	/**
	 * marks every viewable channel's latest message as read for `account`.
	 *
	 * @param account target account
	 */
	readEverything(account: Account): void {
		for (const channel of this.channels.values()) {
			if (channel.last_message_id && this.canView(channel, account.user.id)) {
				this.readStateOf(account, channel).last_message_id = channel.last_message_id;
			}
		}
	}

	/**
	 * checks whether `message` notifies `userId` (via DM, direct mention, role mention, or `@everyone`).
	 *
	 * @param message message to test
	 * @param channel channel containing `message`
	 * @param userId recipient user ID
	 * @returns whether `userId` is notified
	 */
	mentionsUser(message: Message, channel: Channel, userId: string): boolean {
		if (message.author_id === userId) {
			return false;
		}
		const roles = this.guilds.get(channel.guild_id ?? '')?.members.get(userId)?.roles ?? [];
		return (
			isPrivate(channel) ||
			message.mention_everyone ||
			message.mentions.includes(userId) ||
			message.mention_roles.some((id) => roles.includes(id))
		);
	}

	/**
	 * counts messages in `channel` newer than `since` that mention `account`.
	 *
	 * @param account target account
	 * @param channel target channel
	 * @param since last acknowledged message ID
	 * @returns unread mention count
	 */
	unreadMentions(account: Account, channel: Channel, since: string): number {
		return this.messagesIn(channel.id).filter(
			(message) => isOlder(since, message.id) && this.mentionsUser(message, channel, account.user.id),
		).length;
	}

	// #endregion
}
