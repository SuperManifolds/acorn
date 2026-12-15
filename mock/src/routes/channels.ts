import { ApiError, type Request, type Router, invalidForm, missingPermissions, unknown } from '../router.ts';
import { byAge, newId, timestamp } from '../world/ids.ts';
import { Permission } from '../world/permissions.ts';
import { type Channel, ChannelType } from '../world/types.ts';
import { type World, isPrivate, isThread } from '../world/world.ts';

import { channelIn, guildIn, messageIn } from './access.ts';
import { announce, join, send } from './messages.ts';

const CHANNEL_FIELDS = [
	'name',
	'topic',
	'position',
	'parent_id',
	'nsfw',
	'permission_overwrites',
	'rate_limit_per_user',
	'bitrate',
	'user_limit',
	'available_tags',
	'applied_tags',
	'default_reaction_emoji',
	'default_sort_order',
	'default_forum_layout',
	'default_auto_archive_duration',
	'flags',
	'icon',
	'owner_id',
];

// broadcasts a channel or thread lifecycle event to its guild members or viewers
const publishChannel = (world: World, event: 'CREATE' | 'UPDATE' | 'DELETE', channel: Channel) => {
	if (isThread(channel)) {
		const { id, guild_id, parent_id, type } = channel;
		world.publish(`THREAD_${event}`, world.viewersOf(channel), (viewer) =>
			event === 'DELETE'
				? { id, guild_id, parent_id, type }
				: {
						...world.showChannel(channel, viewer.user.id),
						...(event === 'CREATE' && { newly_created: true }),
					},
		);
		return;
	}
	const guild = channel.guild_id && world.guilds.get(channel.guild_id);
	world.publish(`CHANNEL_${event}`, guild ? world.membersOf(guild) : world.viewersOf(channel), (viewer) =>
		world.showChannel(channel, viewer.user.id),
	);
};

const overwritesOf = (given: any[] | undefined) =>
	(given ?? []).map(({ id, type, allow, deny }) => ({
		id: String(id),
		type: Number(type) as 0 | 1,
		allow: String(allow ?? 0),
		deny: String(deny ?? 0),
	}));

// creates a thread under `parent` and broadcasts `THREAD_CREATE`
const startThread = (request: Request, parent: Channel, about: Partial<Channel>): Channel => {
	const { world, me, body } = request;
	const isOpen = (body.type ?? ChannelType.PUBLIC_THREAD) !== ChannelType.PRIVATE_THREAD;
	const needed = isOpen ? Permission.CREATE_PUBLIC_THREADS : Permission.CREATE_PRIVATE_THREADS;
	if (!(world.permissionsIn(parent, me.user.id) & needed)) {
		throw missingPermissions();
	}
	if (!body.name) {
		throw invalidForm('name', 'BASE_TYPE_REQUIRED', 'This field is required');
	}
	const thread = world.addThread(parent, body.name, me.user.id, {
		...(!isOpen && { type: ChannelType.PRIVATE_THREAD }),
		rate_limit_per_user: body.rate_limit_per_user ?? 0,
		...about,
	});
	thread.thread_metadata!.auto_archive_duration = body.auto_archive_duration ?? 4320;
	publishChannel(world, 'CREATE', thread);
	return thread;
};

/**
 * registers channel, DM, and thread routes.
 *
 * @param router target API router
 */
export const channelRoutes = (router: Router): void => {
	router.on('GET', '/channels/:channel', (request) =>
		request.world.showChannel(channelIn(request), request.me.user.id),
	);

	router.on('PATCH', '/channels/:channel', (request) => {
		const { world, me, body } = request;
		const channel = channelIn(request);
		const allowed = world.permissionsIn(channel, me.user.id);
		const isOwnThread = isThread(channel) && channel.owner_id === me.user.id;
		const needed = isThread(channel) ? Permission.MANAGE_THREADS : Permission.MANAGE_CHANNELS;
		if (!isOwnThread && !(allowed & needed)) {
			throw missingPermissions();
		}
		for (const field of CHANNEL_FIELDS) {
			if (body[field] !== undefined) {
				channel[field] = field === 'permission_overwrites' ? overwritesOf(body[field]) : body[field];
			}
		}
		const details = channel.thread_metadata;
		if (details) {
			if (body.archived !== undefined && body.archived !== details.archived) {
				details.archived = body.archived;
				details.archive_timestamp = timestamp();
			}
			details.locked = body.locked ?? details.locked;
			details.auto_archive_duration = body.auto_archive_duration ?? details.auto_archive_duration;
		}
		publishChannel(world, 'UPDATE', channel);
		return world.showChannel(channel, me.user.id);
	});

	router.on('DELETE', '/channels/:channel', (request) => {
		const { world, me } = request;
		const channel = channelIn(request);
		const shown = world.showChannel(channel, me.user.id);
		if (channel.type === ChannelType.DM) {
			me.closedDms.add(channel.id);
			world.publish('CHANNEL_DELETE', [me], shown);
			return shown;
		}
		if (channel.type === ChannelType.GROUP_DM) {
			channel.recipients = channel.recipients!.filter((id) => id !== me.user.id);
			world.publish('CHANNEL_DELETE', [me], shown);
			world.publish('CHANNEL_RECIPIENT_REMOVE', world.viewersOf(channel), {
				channel_id: channel.id,
				user: world.showUser(me.user.id),
			});
			return shown;
		}
		const needed = isThread(channel) ? Permission.MANAGE_THREADS : Permission.MANAGE_CHANNELS;
		if (!(world.permissionsIn(channel, me.user.id) & needed)) {
			throw missingPermissions();
		}
		publishChannel(world, 'DELETE', channel);
		world.removeChannel(channel);
		return shown;
	});

	router.on('GET', '/guilds/:guild/channels', (request) =>
		request.world
			.channelsOf(guildIn(request).id)
			.map((channel) => request.world.showChannel(channel, request.me.user.id)),
	);
	router.on('POST', '/guilds/:guild/channels', (request) => {
		const { world, me, body } = request;
		const guild = guildIn(request, Permission.MANAGE_CHANNELS);
		if (!body.name) {
			throw invalidForm('name', 'BASE_TYPE_REQUIRED', 'This field is required');
		}
		const siblings = world.channelsOf(guild.id).filter((c) => c.parent_id === (body.parent_id ?? null));
		const about: Partial<Channel> = { position: siblings.length };
		for (const field of CHANNEL_FIELDS) {
			if (body[field] !== undefined) {
				about[field] = body[field];
			}
		}
		about.permission_overwrites = overwritesOf(body.permission_overwrites);
		const channel = world.addChannel(guild.id, body.type ?? ChannelType.TEXT, body.name, about);
		publishChannel(world, 'CREATE', channel);
		return world.showChannel(channel, me.user.id);
	});
	router.on('PATCH', '/guilds/:guild/channels', (request) => {
		const { world, body } = request;
		const guild = guildIn(request, Permission.MANAGE_CHANNELS);
		for (const { id, position, parent_id } of body) {
			const channel = world.channels.get(id);
			if (channel?.guild_id !== guild.id) {
				throw unknown('Channel');
			}
			channel.position = position ?? channel.position;
			channel.parent_id = parent_id === undefined ? channel.parent_id : parent_id;
			publishChannel(world, 'UPDATE', channel);
		}
	});

	router.on('PUT', '/channels/:channel/permissions/:overwrite', (request) => {
		const { world, params, body } = request;
		const channel = channelIn(request, Permission.MANAGE_ROLES);
		channel.permission_overwrites = [
			...channel.permission_overwrites!.filter((o) => o.id !== params.overwrite),
			...overwritesOf([{ ...body, id: params.overwrite }]),
		];
		publishChannel(world, 'UPDATE', channel);
	});
	router.on('DELETE', '/channels/:channel/permissions/:overwrite', (request) => {
		const channel = channelIn(request, Permission.MANAGE_ROLES);
		channel.permission_overwrites = channel.permission_overwrites!.filter(
			(o) => o.id !== request.params.overwrite,
		);
		publishChannel(request.world, 'UPDATE', channel);
	});

	// #region DMs

	router.on('GET', '/users/@me/channels', ({ world, me }) =>
		world
			.dmsOf(me.user.id)
			.filter((dm) => !me.closedDms.has(dm.id))
			.map((dm) => world.showChannel(dm, me.user.id)),
	);
	router.on('POST', '/users/@me/channels', ({ world, me, body }) => {
		const others: string[] = [...new Set<string>(body.recipients ?? [body.recipient_id])].filter(
			(id) => id !== me.user.id,
		);
		if (!others.length || others.some((id) => !world.users.has(id))) {
			throw new ApiError(400, 50033, 'Invalid Recipient(s)');
		}
		const existing =
			others.length === 1 &&
			world.dmsOf(me.user.id).find((dm) => dm.type === ChannelType.DM && dm.recipients!.includes(others[0]));
		if (existing) {
			if (me.closedDms.delete(existing.id)) {
				world.publish('CHANNEL_CREATE', [me], world.showChannel(existing, me.user.id));
			}
			return world.showChannel(existing, me.user.id);
		}
		const isGroup = others.length > 1;
		const dm = world.addDm(
			[me.user.id, ...others],
			isGroup ? { name: null, icon: null, owner_id: me.user.id } : {},
		);
		if (!isGroup) {
			// the other side gets the DM with its first message
			world.accounts.get(others[0])?.closedDms.add(dm.id);
		}
		world.publish('CHANNEL_CREATE', isGroup ? world.viewersOf(dm) : [me], (viewer) =>
			world.showChannel(dm, viewer.user.id),
		);
		return world.showChannel(dm, me.user.id);
	});

	router.on('PUT', '/channels/:channel/recipients/:user', (request) => {
		const { world, me, params } = request;
		const channel = channelIn(request);
		if (!isPrivate(channel) || !world.users.has(params.user)) {
			throw unknown('User');
		}
		if (channel.type === ChannelType.DM) {
			const group = world.addDm([...channel.recipients!, params.user], {
				name: null,
				icon: null,
				owner_id: me.user.id,
			});
			publishChannel(world, 'CREATE', group);
			return world.showChannel(group, me.user.id);
		}
		if (!channel.recipients!.includes(params.user)) {
			const before = world.viewersOf(channel);
			channel.recipients!.push(params.user);
			world.publish('CHANNEL_RECIPIENT_ADD', before, {
				channel_id: channel.id,
				user: world.showUser(params.user),
			});
			const added = world.accounts.get(params.user);
			world.publish('CHANNEL_CREATE', added ? [added] : [], world.showChannel(channel, params.user));
			const notice = world.addMessage(channel, me.user.id, '', { type: 1, mentions: [params.user] });
			announce(world, channel, notice);
		}
		return undefined;
	});
	router.on('DELETE', '/channels/:channel/recipients/:user', (request) => {
		const { world, me, params } = request;
		const channel = channelIn(request);
		if (channel.type !== ChannelType.GROUP_DM || channel.owner_id !== me.user.id) {
			throw missingPermissions();
		}
		const removed = world.accounts.get(params.user);
		world.publish('CHANNEL_DELETE', removed ? [removed] : [], world.showChannel(channel, params.user));
		channel.recipients = channel.recipients!.filter((id) => id !== params.user);
		world.publish('CHANNEL_RECIPIENT_REMOVE', world.viewersOf(channel), {
			channel_id: channel.id,
			user: world.showUser(params.user),
		});
	});
	router.on('GET', '/channels/:channel/call', (request) => {
		channelIn(request);
		return { ringable: true };
	});

	// #endregion

	// #region threads

	router.on('POST', '/channels/:channel/messages/:message/threads', (request) => {
		const { world, me } = request;
		const parent = channelIn(request);
		const message = messageIn(request, parent);
		if (world.channels.has(message.id)) {
			throw new ApiError(400, 160004, 'A thread has already been created for this message');
		}
		const thread = startThread(request, parent, { id: message.id });
		message.flags |= 1 << 5;
		world.publish('MESSAGE_UPDATE', world.viewersOf(parent), (viewer) => ({
			...world.showMessage(message, viewer.user.id),
			guild_id: parent.guild_id,
		}));
		return world.showChannel(thread, me.user.id);
	});
	router.on('POST', '/channels/:channel/threads', async (request) => {
		const { world, me, body } = request;
		const parent = channelIn(request);
		if (parent.type !== ChannelType.FORUM) {
			const thread = startThread(request, parent, {});
			const notice = world.addMessage(parent, me.user.id, thread.name!, {
				type: 18,
				message_reference: { type: 0, channel_id: thread.id, guild_id: thread.guild_id },
			});
			announce(world, parent, notice);
			return world.showChannel(thread, me.user.id);
		}
		// a post's first message has the thread's ID
		const id = newId();
		const thread = startThread(request, parent, { id, applied_tags: body.applied_tags ?? [] });
		parent.last_message_id = id;
		const message = await send({ ...request, body: body.message ?? {} }, thread, id).catch((error) => {
			world.removeChannel(thread);
			throw error;
		});
		return { ...world.showChannel(thread, me.user.id), message };
	});

	router.on('GET', '/channels/:channel/threads/search', (request) => {
		const { world, me, query } = request;
		const parent = channelIn(request, Permission.READ_MESSAGE_HISTORY);
		const archived = query.get('archived');
		const name = query.get('name')?.toLowerCase();
		const tags = query.getAll('tag').flatMap((tag) => tag.split(','));
		const found = world
			.threadsOf(parent.guild_id!)
			.filter((thread) => thread.parent_id === parent.id && world.canView(thread, me.user.id))
			.filter((thread) => archived === null || String(thread.thread_metadata!.archived) === archived)
			.filter((thread) => !name || thread.name!.toLowerCase().includes(name))
			.filter((thread) => !tags.length || tags.some((tag) => thread.applied_tags?.includes(tag)));
		const latest = (thread: Channel) => thread.last_message_id ?? thread.id;
		const by = query.get('sort_by') === 'creation_time' ? (thread: Channel) => thread.id : latest;
		found.sort((a, b) => byAge(by(b), by(a)));
		if (query.get('sort_order') === 'asc') {
			found.reverse();
		}
		const offset = Number(query.get('offset') ?? 0);
		const limit = Number(query.get('limit') ?? 25);
		const threads = found.slice(offset, offset + limit);
		const guild = world.guilds.get(parent.guild_id!)!;
		return {
			threads: threads.map((thread) => {
				const { member: _, ...shown } = world.showChannel(thread, me.user.id);
				const owner = guild.members.get(thread.owner_id!);
				return { ...shown, ...(owner && { owner: world.showMember(owner) }) };
			}),
			members: threads.flatMap((thread) => world.showChannel(thread, me.user.id).member ?? []),
			total_results: found.length,
			has_more: offset + limit < found.length,
			...(parent.type === ChannelType.FORUM && {
				first_messages: threads.flatMap((thread) => {
					const first = world.findMessage(thread.id, thread.id);
					return first ? [world.showMessage(first, me.user.id)] : [];
				}),
			}),
		};
	});

	router.on('POST', '/channels/:channel/post-data', (request) => {
		const { world, me, body } = request;
		channelIn(request);
		const shown = (body.thread_ids as string[]).flatMap((id) => {
			const thread = world.channels.get(id);
			const guild = thread?.guild_id && world.guilds.get(thread.guild_id);
			if (!thread || !guild || !world.canView(thread, me.user.id)) {
				return [];
			}
			const first = world.findMessage(id, id);
			const owner = guild.members.get(thread.owner_id!);
			return [
				[
					id,
					{
						first_message: first ? world.showMessage(first, me.user.id) : null,
						owner: owner ? world.showMember(owner) : null,
					},
				],
			];
		});
		return { threads: Object.fromEntries(shown) };
	});

	router.on('PUT', '/channels/:channel/thread-members/@me', (request) =>
		join(request.world, channelIn(request), request.me.user.id),
	);
	router.on('PUT', '/channels/:channel/thread-members/:user', (request) =>
		join(request.world, channelIn(request), request.params.user),
	);
	const leave = (request: Request, userId: string) => {
		const { world } = request;
		const thread = channelIn(request);
		const viewers = world.viewersOf(thread);
		thread.threadMembers = thread.threadMembers!.filter((member) => member.user_id !== userId);
		world.publish('THREAD_MEMBERS_UPDATE', viewers, {
			id: thread.id,
			guild_id: thread.guild_id,
			member_count: thread.threadMembers.length,
			removed_member_ids: [userId],
			member_ids_preview: thread.threadMembers.map((member) => member.user_id).slice(0, 8),
		});
	};
	router.on('DELETE', '/channels/:channel/thread-members/@me', (request) =>
		leave(request, request.me.user.id),
	);
	router.on('DELETE', '/channels/:channel/thread-members/:user', (request) => {
		channelIn(request, Permission.MANAGE_THREADS);
		leave(request, request.params.user);
	});
	router.on('PATCH', '/channels/:channel/thread-members/@me/settings', (request) => {
		channelIn(request);
		return { ...request.body, id: request.params.channel, user_id: request.me.user.id };
	});
	router.on('GET', '/channels/:channel/thread-members', (request) => {
		const thread = channelIn(request);
		return thread.threadMembers!.map((member) => ({ ...member, id: thread.id, flags: 1 }));
	});

	// #endregion
};
