import { ApiError, Reply, type Request, type Router, invalidForm, unknown } from '../router.ts';
import { timestamp } from '../world/ids.ts';
import { mergeSettings } from '../world/proto.ts';
import type { Account, Relationship } from '../world/types.ts';
import { type World, isPrivate } from '../world/world.ts';

// updates or removes an account's relationship with `userId` and dispatches the gateway event
const relate = (world: World, account: Account, userId: string, type: Relationship['type'] | undefined) => {
	const before = account.relationships.get(userId);
	if (type === undefined) {
		if (before) {
			account.relationships.delete(userId);
			world.publish('RELATIONSHIP_REMOVE', [account], {
				id: userId,
				type: before.type,
				nickname: before.nickname,
			});
		}
		return;
	}
	if (before?.type === type) {
		return;
	}
	account.relationships.set(userId, {
		type,
		nickname: type === 1 ? (before?.nickname ?? null) : null,
		since: timestamp(),
		user_ignored: before?.user_ignored ?? false,
	});
	world.publish('RELATIONSHIP_ADD', [account], {
		...world.showRelationship(account, userId),
		user: world.showUser(userId),
		should_notify: type === 1 || type === 3,
	});
};

// sends a friend request, or accepts if an incoming request already exists
const befriend = (world: World, me: Account, userId: string) => {
	const other = world.accounts.get(userId);
	if (!other || other === me || world.isBlocked(userId, me.user.id)) {
		throw new ApiError(400, 80000, 'Incoming friend requests disabled.');
	}
	if (me.relationships.get(userId)?.type === 1) {
		throw new ApiError(400, 80007, 'You are already friends with that user.');
	}
	const accepts = me.relationships.get(userId)?.type === 3;
	relate(world, me, userId, accepts ? 1 : 4);
	relate(world, other, me.user.id, accepts ? 1 : 3);
};

const DEFAULT_GUILD_SETTINGS = {
	channel_overrides: [],
	flags: 0,
	hide_muted_channels: false,
	message_notifications: 3,
	mobile_push: true,
	mute_scheduled_events: false,
	muted: false,
	mute_config: null,
	notify_highlights: 0,
	suppress_everyone: false,
	suppress_roles: false,
};

/**
 * registers user, profile, relationship, note, settings, and affinity routes.
 *
 * @param router target API router
 */
export const userRoutes = (router: Router): void => {
	router.on('GET', '/users/@me', ({ world, me }) => world.showSelf(me));
	const updateSelf = ({ world, me, body }: Request) => {
		const { user } = me;
		if (body.date_of_birth !== undefined) {
			const born = new Date(body.date_of_birth);
			const adult = new Date(born);
			adult.setFullYear(born.getFullYear() + 18);
			me.age = adult <= new Date() ? 'adult' : 'teen';
		}
		if (body.username !== undefined && world.accountNamed(body.username) && body.username !== user.username) {
			throw invalidForm('username', 'USERNAME_ALREADY_TAKEN', 'Username is unavailable.');
		}
		for (const field of ['username', 'global_name', 'avatar', 'bio', 'pronouns'] as const) {
			if (body[field] !== undefined) {
				Object.assign(user, { [field]: body[field] });
			}
		}
		world.publish('USER_UPDATE', [me], world.showSelf(me));
		for (const guild of world.guildsOf(user.id)) {
			world.publish('GUILD_MEMBER_UPDATE', world.membersOf(guild), {
				guild_id: guild.id,
				...world.showMember(guild.members.get(user.id)!),
			});
		}
		return world.showSelf(me);
	};
	router.on('PATCH', '/users/@me', updateSelf);
	router.on('PATCH', '/users/@me/profile', (request) => {
		updateSelf(request);
		const { bio, pronouns } = request.me.user;
		return { bio, pronouns, accent_color: null, banner: null, theme_colors: null };
	});

	router.on('GET', '/users/:user', ({ world, params }) => {
		if (!world.users.has(params.user)) {
			throw unknown('User');
		}
		return world.showUser(params.user);
	});
	router.on('GET', '/users/:user/profile', ({ world, me, params, query }) => {
		const userId = params.user === '@me' ? me.user.id : params.user;
		const user = world.users.get(userId);
		const mutual = world.guildsOf(userId).filter((guild) => guild.members.has(me.user.id));
		const isKnown = mutual.length || me.relationships.has(userId) || userId === me.user.id;
		if (!user || (!isKnown && !world.dmsOf(me.user.id).some((dm) => dm.recipients!.includes(userId)))) {
			throw unknown('User');
		}
		const friendsOf = (account: Account | undefined) =>
			[...(account?.relationships ?? [])].filter(([, { type }]) => type === 1).map(([id]) => id);
		const theirs = friendsOf(world.accounts.get(userId));
		const friends = userId === me.user.id ? [] : friendsOf(me).filter((id) => theirs.includes(id));
		const guildId = query.get('guild_id');
		const member = guildId && world.guilds.get(guildId)?.members.get(userId);
		return {
			user: { ...world.showUser(userId), bio: user.bio },
			user_profile: {
				bio: user.bio,
				pronouns: user.pronouns,
				accent_color: null,
				banner: null,
				theme_colors: null,
				popout_animation_particle_type: null,
				emoji: null,
				profile_effect: null,
				collectibles: [],
			},
			badges: [],
			guild_badges: [],
			connected_accounts: [],
			widgets: [],
			premium_type: 0,
			premium_since: null,
			premium_guild_since: null,
			legacy_username: null,
			...(query.get('with_mutual_guilds') !== 'false' && {
				mutual_guilds: mutual.map((guild) => ({ id: guild.id, nick: guild.members.get(userId)!.nick })),
			}),
			...(query.get('with_mutual_friends') === 'true' && {
				mutual_friends: friends.map((id) => world.showUser(id)),
			}),
			mutual_friends_count: friends.length,
			...(member && {
				guild_member: world.showMember(member),
				guild_member_profile: {
					guild_id: guildId,
					bio: '',
					pronouns: '',
					banner: null,
					accent_color: null,
					theme_colors: null,
				},
			}),
		};
	});
	router.on('GET', '/users/:user/relationships', ({ world, me, params }) => {
		const theirs = world.accounts.get(params.user)?.relationships;
		return [...me.relationships]
			.filter(([id, { type }]) => type === 1 && theirs?.get(id)?.type === 1)
			.map(([id]) => world.showUser(id));
	});

	// #region relationships

	router.on('GET', '/users/@me/relationships', ({ world, me }) =>
		[...me.relationships.keys()].map((id) => ({
			...world.showRelationship(me, id),
			user: world.showUser(id),
		})),
	);
	router.on('POST', '/users/@me/relationships', ({ world, me, body }) => {
		const other = world.accountNamed(body.username);
		if (!other) {
			throw new ApiError(400, 80004, 'No users with DiscordTag exist');
		}
		befriend(world, me, other.user.id);
	});
	router.on('PUT', '/users/@me/relationships/:user', ({ world, me, params, body }) => {
		if (body?.type === 2) {
			relate(world, me, params.user, 2);
			const other = world.accounts.get(params.user);
			if (other && other.relationships.get(me.user.id)?.type !== 2) {
				relate(world, other, me.user.id, undefined);
			}
		} else {
			befriend(world, me, params.user);
		}
	});
	router.on('PATCH', '/users/@me/relationships/:user', ({ world, me, params, body }) => {
		const relationship = me.relationships.get(params.user);
		if (!relationship) {
			throw unknown('User');
		}
		relationship.nickname = body.nickname || null;
		world.publish('RELATIONSHIP_UPDATE', [me], world.showRelationship(me, params.user));
	});
	router.on('DELETE', '/users/@me/relationships/:user', ({ world, me, params }) => {
		const before = me.relationships.get(params.user)?.type;
		relate(world, me, params.user, undefined);
		const other = world.accounts.get(params.user);
		if (other && before !== 2 && other.relationships.get(me.user.id)?.type !== 2) {
			relate(world, other, me.user.id, undefined);
		}
	});
	const ignore = ({ world, me, params }: Request, ignored: boolean) => {
		const before = me.relationships.get(params.user);
		me.relationships.set(params.user, {
			type: 0,
			nickname: null,
			since: timestamp(),
			...before,
			user_ignored: ignored,
		});
		world.publish(before ? 'RELATIONSHIP_UPDATE' : 'RELATIONSHIP_ADD', [me], {
			...world.showRelationship(me, params.user),
			user: world.showUser(params.user),
		});
	};
	router.on('PUT', '/users/@me/relationships/:user/ignore', (request) => ignore(request, true));
	router.on('DELETE', '/users/@me/relationships/:user/ignore', (request) => ignore(request, false));

	// #endregion

	// #region notes

	router.on('GET', '/users/@me/notes', ({ me }) => Object.fromEntries(me.notes));
	router.on('GET', '/users/@me/notes/:user', ({ me, params }) => {
		const note = me.notes.get(params.user);
		if (!note) {
			throw unknown('User');
		}
		return { user_id: me.user.id, note_user_id: params.user, note };
	});
	router.on('PUT', '/users/@me/notes/:user', ({ world, me, params, body }) => {
		if (body.note) {
			me.notes.set(params.user, body.note);
		} else {
			me.notes.delete(params.user);
		}
		world.publish('USER_NOTE_UPDATE', [me], { id: params.user, note: body.note ?? '' });
	});

	// #endregion

	// #region settings

	router.on('GET', '/users/@me/settings-proto/:type', ({ me, params }) => ({
		settings: me.settings.get(Number(params.type)) ?? '',
	}));
	router.on('PATCH', '/users/@me/settings-proto/:type', ({ world, me, params, body }) => {
		const type = Number(params.type);
		let settings: string;
		try {
			settings = mergeSettings(me.settings.get(type) ?? '', body.settings);
		} catch {
			throw invalidForm('settings', 'INVALID_USER_SETTINGS_DATA', 'Invalid user settings data.');
		}
		me.settings.set(type, settings);
		world.publish('USER_SETTINGS_PROTO_UPDATE', [me], {
			settings: { type, proto: body.settings },
			partial: true,
		});
		return { settings };
	});

	const changeGuildSettings = (world: World, me: Account, guildId: string, changes: any) => {
		const before = me.guildSettings.get(guildId) ?? DEFAULT_GUILD_SETTINGS;
		const overrides = new Map(
			(before.channel_overrides as { channel_id: string }[]).map((o) => [o.channel_id, o]),
		);
		for (const [id, override] of Object.entries(
			(changes.channel_overrides ?? {}) as Record<string, object>,
		)) {
			overrides.set(id, {
				collapsed: false,
				flags: 0,
				message_notifications: 3,
				muted: false,
				mute_config: null,
				...overrides.get(id),
				...override,
				channel_id: id,
			} as { channel_id: string });
		}
		const after = {
			...before,
			...changes,
			guild_id: guildId || null,
			channel_overrides: [...overrides.values()],
			version: ++me.version,
		};
		me.guildSettings.set(guildId, after);
		world.publish('USER_GUILD_SETTINGS_UPDATE', [me], after);
		return after;
	};
	const keyOf = (guildId: string) => (guildId === '@me' || guildId === 'null' ? '' : guildId);
	router.on('PATCH', '/users/@me/guilds/settings', ({ world, me, body }) =>
		Object.entries(body.guilds as Record<string, object>).map(([id, changes]) =>
			changeGuildSettings(world, me, keyOf(id), changes),
		),
	);
	router.on('PATCH', '/users/@me/guilds/:guild/settings', ({ world, me, params, body }) =>
		changeGuildSettings(world, me, keyOf(params.guild), body),
	);

	// #endregion

	router.on('GET', '/users/@me/affinities/users', ({ me }) => ({
		user_affinities: [...me.relationships]
			.filter(([, { type }]) => type === 1)
			.map(([id]) => ({ user_id: id, affinity: 1 })),
		inverse_user_affinities: [],
	}));
	router.on('GET', '/users/@me/affinities/v2/users', ({ me }) => ({
		user_affinities: [...me.relationships]
			.filter(([, { type }]) => type === 1)
			.map(([id], rank) => ({
				other_user_id: id,
				user_segment: 'HIGH',
				other_user_segment: 'HIGH',
				is_friend: true,
				dm_probability: 1,
				dm_rank: rank + 1,
				vc_probability: 1,
				vc_rank: rank + 1,
				server_message_probability: 1,
				server_message_rank: rank + 1,
				communication_probability: 1,
				communication_rank: rank + 1,
			})),
	}));
	router.on('GET', '/users/@me/affinities/guilds', ({ world, me }) => ({
		guild_affinities: world.guildsOf(me.user.id).map((guild) => ({ guild_id: guild.id, affinity: 1 })),
	}));
	router.on('GET', '/users/@me/affinities/channels', ({ world, me }) => ({
		channel_affinities: [...world.channels.values()]
			.filter((channel) => isPrivate(channel) && world.canView(channel, me.user.id))
			.map((channel) => ({ channel_id: channel.id, affinity: 1 })),
	}));
	router.on('POST', '/auth/logout', () => new Reply(204));
};
