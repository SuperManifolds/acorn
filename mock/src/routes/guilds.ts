import { randomBytes } from 'node:crypto';

import type { Gateway } from '../gateway.ts';
import { type Request, type Router, invalidForm, missingPermissions, unknown } from '../router.ts';
import { newId, timestamp } from '../world/ids.ts';
import { DEFAULT_PERMISSIONS, Permission } from '../world/permissions.ts';
import { ChannelType, type Guild, type Member } from '../world/types.ts';
import type { World } from '../world/world.ts';

import { channelIn, guildIn } from './access.ts';
import { announce } from './messages.ts';

const GUILD_FIELDS = [
	'name',
	'icon',
	'description',
	'afk_channel_id',
	'afk_timeout',
	'system_channel_id',
	'system_channel_flags',
	'rules_channel_id',
	'verification_level',
	'default_message_notifications',
	'explicit_content_filter',
	'owner_configured_content_level',
	'premium_progress_bar_enabled',
	'features',
];

/**
 * registers guild, member, role, ban, and invite routes.
 *
 * @param router target API router
 * @param gateway gateway used to refresh member lists on membership or role changes
 */
export const guildRoutes = (router: Router, gateway: Gateway): void => {
	const publishGuild = (world: World, guild: Guild) =>
		world.publish('GUILD_UPDATE', world.membersOf(guild), {
			guild_id: guild.id,
			...world.showGuildOverRest(guild),
		});

	const publishMember = (world: World, guild: Guild, member: Member) => {
		world.publish('GUILD_MEMBER_UPDATE', world.membersOf(guild), {
			guild_id: guild.id,
			...world.showMember(member),
		});
		gateway.refreshMemberLists(guild.id);
	};

	const enter = (world: World, guild: Guild, userId: string) => {
		const others = world.membersOf(guild);
		const member = world.addMember(guild, userId);
		const account = world.accounts.get(userId);
		if (account) {
			world.publish('GUILD_CREATE', [account], {
				...world.showGuild(guild, account),
				members: [world.showMember(member)],
				presences: [],
				voice_states: [],
				activity_instances: [],
			});
		}
		world.publish('GUILD_MEMBER_ADD', others, { guild_id: guild.id, ...world.showMember(member) });
		gateway.refreshMemberLists(guild.id);
		const welcome = guild.properties.system_channel_id as string | null;
		const channel = welcome && world.channels.get(welcome);
		if (channel) {
			announce(world, channel, world.addMessage(channel, userId, '', { type: 7 }));
		}
	};

	const exit = (world: World, guild: Guild, userId: string) => {
		const account = world.accounts.get(userId);
		guild.members.delete(userId);
		world.publish('GUILD_DELETE', account ? [account] : [], { id: guild.id });
		world.publish('GUILD_MEMBER_REMOVE', world.membersOf(guild), {
			guild_id: guild.id,
			user: world.showUser(userId),
		});
		gateway.refreshMemberLists(guild.id);
	};

	// #region servers

	router.on('GET', '/users/@me/guilds', ({ world, me }) =>
		world.guildsOf(me.user.id).map(({ id, properties }) => ({
			id,
			name: properties.name,
			icon: properties.icon,
			banner: properties.banner,
			owner: properties.owner_id === me.user.id,
			features: properties.features,
		})),
	);
	router.on('GET', '/guilds/:guild', (request) => ({
		...request.world.showGuildOverRest(guildIn(request)),
		approximate_member_count: guildIn(request).members.size,
	}));
	router.on('POST', '/guilds', ({ world, me, body }) => {
		if (!body.name) {
			throw invalidForm('name', 'BASE_TYPE_REQUIRED', 'This field is required');
		}
		const id = newId();
		const guild = world.addGuild(id, body.name, me.user.id, DEFAULT_PERMISSIONS);
		world.addMember(guild, me.user.id);
		const text = world.addChannel(id, ChannelType.CATEGORY, 'Text Channels');
		const voice = world.addChannel(id, ChannelType.CATEGORY, 'Voice Channels', { position: 1 });
		const general = world.addChannel(id, ChannelType.TEXT, 'general', { parent_id: text.id });
		world.addChannel(id, ChannelType.VOICE, 'General', { parent_id: voice.id });
		guild.properties.system_channel_id = general.id;
		world.publish('GUILD_CREATE', [me], {
			...world.showGuild(guild, me),
			members: [world.showMember(guild.members.get(me.user.id)!)],
			presences: [],
			voice_states: [],
			activity_instances: [],
		});
		return world.showGuildOverRest(guild);
	});
	router.on('PATCH', '/guilds/:guild', (request) => {
		const { world, body } = request;
		const guild = guildIn(request, Permission.MANAGE_GUILD);
		for (const field of GUILD_FIELDS) {
			if (body[field] !== undefined) {
				guild.properties[field] = body[field];
			}
		}
		publishGuild(world, guild);
		return world.showGuildOverRest(guild);
	});
	const removeGuild = (request: Request) => {
		const { world, me } = request;
		const guild = guildIn(request);
		if (guild.properties.owner_id !== me.user.id) {
			throw missingPermissions();
		}
		const members = world.membersOf(guild);
		for (const channel of world.channelsOf(guild.id)) {
			world.removeChannel(channel);
		}
		world.guilds.delete(guild.id);
		world.publish('GUILD_DELETE', members, { id: guild.id });
	};
	router.on('DELETE', '/guilds/:guild', removeGuild);
	router.on('POST', '/guilds/:guild/delete', removeGuild);
	router.on('DELETE', '/users/@me/guilds/:guild', (request) => {
		const guild = guildIn(request);
		if (guild.properties.owner_id === request.me.user.id) {
			throw invalidForm('guild_id', 'GUILD_OWNER', 'You own this server');
		}
		exit(request.world, guild, request.me.user.id);
	});
	router.on('POST', '/guilds/:guild/ack', (request) => {
		const { world, me } = request;
		for (const channel of world.channelsOf(guildIn(request).id)) {
			if (channel.last_message_id && world.canView(channel, me.user.id)) {
				const state = world.readStateOf(me, channel);
				state.last_message_id = channel.last_message_id;
				state.mention_count = 0;
				world.publish('MESSAGE_ACK', [me], {
					channel_id: channel.id,
					message_id: channel.last_message_id,
					version: ++me.version,
				});
			}
		}
	});

	// #endregion

	// #region members

	const memberIn = (request: Request, guild: Guild) => {
		const member = guild.members.get(request.params.member);
		if (!member) {
			throw unknown('Member');
		}
		return member;
	};
	router.on('GET', '/guilds/:guild/members/search', (request) => {
		const { world, query } = request;
		const wanted = (query.get('query') ?? '').toLowerCase();
		return [...guildIn(request).members.values()]
			.filter((member) =>
				[member.nick, world.users.get(member.user_id)?.username].some((name) =>
					name?.toLowerCase().startsWith(wanted),
				),
			)
			.slice(0, Number(query.get('limit') ?? 1))
			.map((member) => world.showMember(member));
	});
	router.on('POST', '/guilds/:guild/members-search', (request) => {
		const { world } = request;
		const guild = guildIn(request, Permission.MANAGE_GUILD);
		return {
			guild_id: guild.id,
			members: [...guild.members.values()].map((member) => ({
				member: world.showMember(member),
				source_invite_code: null,
				join_source_type: 0,
				inviter_id: null,
			})),
			page_result_count: guild.members.size,
			total_result_count: guild.members.size,
		};
	});
	router.on('GET', '/guilds/:guild/members/:member', (request) =>
		request.world.showMember(memberIn(request, guildIn(request))),
	);
	router.on('PATCH', '/guilds/:guild/members/@me', (request) => {
		const { world, me, body } = request;
		const guild = guildIn(request);
		const member = guild.members.get(me.user.id)!;
		member.nick = body.nick === undefined ? member.nick : body.nick || null;
		publishMember(world, guild, member);
		return world.showMember(member);
	});
	router.on('PATCH', '/guilds/:guild/members/:member', (request) => {
		const { world, body } = request;
		const needed =
			(body.nick === undefined ? 0n : Permission.MANAGE_NICKNAMES) |
			(body.roles === undefined ? 0n : Permission.MANAGE_ROLES) |
			(body.communication_disabled_until === undefined ? 0n : Permission.MODERATE_MEMBERS);
		const guild = guildIn(request, needed);
		const member = memberIn(request, guild);
		member.nick = body.nick === undefined ? member.nick : body.nick || null;
		member.roles = body.roles ?? member.roles;
		if (body.communication_disabled_until !== undefined) {
			member.communication_disabled_until = body.communication_disabled_until;
		}
		publishMember(world, guild, member);
		return world.showMember(member);
	});
	router.on('DELETE', '/guilds/:guild/members/:member', (request) => {
		const guild = guildIn(request, Permission.KICK_MEMBERS);
		exit(request.world, guild, memberIn(request, guild).user_id);
	});
	router.on('GET', '/guilds/:guild/bans', (request) =>
		[...guildIn(request, Permission.BAN_MEMBERS).bans].map(([userId, { reason }]) => ({
			reason,
			user: request.world.showUser(userId),
		})),
	);
	router.on('PUT', '/guilds/:guild/bans/:member', (request) => {
		const { world, params, body } = request;
		const guild = guildIn(request, Permission.BAN_MEMBERS);
		guild.bans.set(params.member, { reason: body?.reason ?? null });
		if (guild.members.has(params.member)) {
			exit(world, guild, params.member);
		}
		world.publish('GUILD_BAN_ADD', world.membersOf(guild), {
			guild_id: guild.id,
			user: world.showUser(params.member),
		});
	});
	router.on('DELETE', '/guilds/:guild/bans/:member', (request) => {
		const { world, params } = request;
		const guild = guildIn(request, Permission.BAN_MEMBERS);
		guild.bans.delete(params.member);
		world.publish('GUILD_BAN_REMOVE', world.membersOf(guild), {
			guild_id: guild.id,
			user: world.showUser(params.member),
		});
	});

	// #endregion

	// #region roles

	router.on('GET', '/guilds/:guild/roles', (request) => guildIn(request).roles);
	router.on('GET', '/guilds/:guild/roles/member-counts', (request) => {
		const guild = guildIn(request);
		const count = (roleId: string) =>
			[...guild.members.values()].filter((m) => m.roles.includes(roleId)).length;
		return Object.fromEntries(guild.roles.map((role) => [role.id, count(role.id)]));
	});
	router.on('POST', '/guilds/:guild/roles', (request) => {
		const { world, body } = request;
		const guild = guildIn(request, Permission.MANAGE_ROLES);
		const permissions = BigInt(body.permissions ?? guild.roles[0].permissions);
		const role = world.makeRole(newId(), body.name ?? 'new role', 1, permissions, {
			color: body.color ?? 0,
			hoist: body.hoist ?? false,
			mentionable: body.mentionable ?? false,
		});
		role.colors.primary_color = role.color;
		// new roles go to the bottom, above `@everyone`
		for (const above of guild.roles) {
			above.position += above.id === guild.id ? 0 : 1;
		}
		guild.roles.push(role);
		world.publish('GUILD_ROLE_CREATE', world.membersOf(guild), { guild_id: guild.id, role });
		return role;
	});
	router.on('PATCH', '/guilds/:guild/roles/:role', (request) => {
		const { world, params, body } = request;
		const guild = guildIn(request, Permission.MANAGE_ROLES);
		const role = guild.roles.find((r) => r.id === params.role);
		if (!role) {
			throw unknown('Role');
		}
		for (const field of [
			'name',
			'color',
			'colors',
			'hoist',
			'mentionable',
			'icon',
			'unicode_emoji',
		] as const) {
			if (body[field] !== undefined) {
				Object.assign(role, { [field]: body[field] });
			}
		}
		if (body.permissions !== undefined) {
			role.permissions = String(body.permissions);
		}
		world.publish('GUILD_ROLE_UPDATE', world.membersOf(guild), { guild_id: guild.id, role });
		gateway.refreshMemberLists(guild.id);
		return role;
	});
	router.on('DELETE', '/guilds/:guild/roles/:role', (request) => {
		const { world, params } = request;
		const guild = guildIn(request, Permission.MANAGE_ROLES);
		if (params.role === guild.id || !guild.roles.some((role) => role.id === params.role)) {
			throw unknown('Role');
		}
		guild.roles = guild.roles.filter((role) => role.id !== params.role);
		for (const member of guild.members.values()) {
			member.roles = member.roles.filter((id) => id !== params.role);
		}
		world.publish('GUILD_ROLE_DELETE', world.membersOf(guild), { guild_id: guild.id, role_id: params.role });
		gateway.refreshMemberLists(guild.id);
	});

	// #endregion

	// #region invites

	const inviteIn = ({ world, params }: Request) => {
		const invite = world.invites.get(params.code);
		if (!invite) {
			throw unknown('Invite');
		}
		return invite;
	};
	router.on('POST', '/channels/:channel/invites', (request) => {
		const { world, me, body } = request;
		const channel = channelIn(request, Permission.CREATE_INSTANT_INVITE);
		if (!channel.guild_id) {
			throw unknown('Guild');
		}
		const same = world.invites
			.values()
			.find((i) => i.channel_id === channel.id && i.inviter_id === me.user.id);
		const invite = same ?? {
			code: randomBytes(6).toString('base64url').slice(0, 8),
			channel_id: channel.id,
			guild_id: channel.guild_id,
			inviter_id: me.user.id,
			uses: 0,
			max_uses: body.max_uses ?? 0,
			max_age: body.max_age ?? 604_800,
			temporary: body.temporary ?? false,
			created_at: timestamp(),
		};
		world.invites.set(invite.code, invite);
		return { ...world.showInvite(invite), ...invite, new_member: false };
	});
	router.on('GET', '/invites/:code', (request) => request.world.showInvite(inviteIn(request)));
	router.on('POST', '/invites/:code', (request) => {
		const { world, me } = request;
		const invite = inviteIn(request);
		const guild = world.guilds.get(invite.guild_id)!;
		if (guild.bans.has(me.user.id)) {
			throw missingPermissions();
		}
		const isNew = !guild.members.has(me.user.id);
		if (isNew) {
			invite.uses++;
			enter(world, guild, me.user.id);
		}
		return { ...world.showInvite(invite), new_member: isNew };
	});
	router.on('DELETE', '/invites/:code', (request) => {
		const invite = inviteIn(request);
		const shown = request.world.showInvite(invite);
		request.world.invites.delete(invite.code);
		return shown;
	});
	const invitesOf = (
		{ world }: Request,
		test: (invite: { guild_id: string; channel_id: string }) => boolean,
	) => [...world.invites.values()].filter(test).map((invite) => ({ ...world.showInvite(invite), ...invite }));
	router.on('GET', '/guilds/:guild/invites', (request) => {
		const { id } = guildIn(request, Permission.MANAGE_GUILD);
		return invitesOf(request, (invite) => invite.guild_id === id);
	});
	router.on('GET', '/channels/:channel/invites', (request) => {
		const { id } = channelIn(request, Permission.MANAGE_CHANNELS);
		return invitesOf(request, (invite) => invite.channel_id === id);
	});

	// #endregion
};
