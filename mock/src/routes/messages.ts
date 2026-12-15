import { ApiError, Reply, type Request, type Router, invalidForm, missingPermissions } from '../router.ts';
import { byAge, idAt, isOlder, newId, timestamp } from '../world/ids.ts';
import { AttachmentFlag, SCAN_VERSION } from '../world/media.ts';
import { Permission } from '../world/permissions.ts';
import {
	type Account,
	type Attachment,
	type Channel,
	ChannelType,
	type Emoji,
	type Message,
} from '../world/types.ts';
import { type World, isPrivate, isThread, sameEmoji } from '../world/world.ts';

import { channelIn, messageIn } from './access.ts';

const DISCORD_EPOCH_DAYS = 1420070400000 / 86_400_000;
const UPLOADS = 'https://discord-attachments-uploads-prd.storage.googleapis.com';

// reads width and height from a PNG IHDR chunk, or returns undefined for other formats
const sizeOf = (data: Buffer): { width: number; height: number } | undefined =>
	data.length >= 24 && data.readUInt32BE(0) === 0x89504e47
		? { width: data.readUInt32BE(16), height: data.readUInt32BE(20) }
		: undefined;

const attach = async ({ world, body, files }: Request, channel: Channel): Promise<Attachment[]> => {
	const described: any[] = body.attachments ?? [];
	const uploaded = await Promise.all(
		files.map(async (file) => ({
			filename: file.name,
			type: file.type || 'application/octet-stream',
			data: Buffer.from(await file.arrayBuffer()),
		})),
	);
	for (const { uploaded_filename, filename } of described) {
		const upload = uploaded_filename && world.uploads.get(`/${uploaded_filename}`);
		if (upload) {
			uploaded.push({ ...upload, filename: filename ?? upload.filename });
		}
	}
	return uploaded.map((file, i) => {
		const id = newId();
		const filename = file.filename.replace(/[^\w.-]+/g, '_');
		const path = `/attachments/${channel.id}/${id}/${filename}`;
		world.uploads.set(path, file);
		return {
			id,
			filename,
			size: file.data.length,
			url: `https://cdn.discordapp.com${path}?ex=ffffffff&is=1&hm=1&`,
			proxy_url: `https://media.discordapp.net${path}?ex=ffffffff&is=1&hm=1&`,
			content_type: file.type,
			content_scan_version: SCAN_VERSION,
			...((described[i]?.is_spoiler || filename.startsWith('SPOILER_')) && { flags: AttachmentFlag.SPOILER }),
			...(described[i]?.description && { description: described[i].description }),
			...sizeOf(file.data),
		};
	});
};

/**
 * broadcasts `MESSAGE_CREATE` to everyone who can view `channel` and updates their unread state.
 *
 * @param world mock world
 * @param channel target channel
 * @param message newly created message
 * @param nonce optional client nonce echoed in the event
 */
export const announce = (world: World, channel: Channel, message: Message, nonce?: unknown): void => {
	const viewers = world.viewersOf(channel);
	for (const viewer of viewers) {
		const state = world.readStateOf(viewer, channel);
		if (viewer.user.id === message.author_id) {
			state.last_message_id = message.id;
			state.mention_count = 0;
		} else if (world.mentionsUser(message, channel, viewer.user.id)) {
			state.mention_count++;
		}
		// a message opens the DM again
		if (viewer.closedDms.delete(channel.id)) {
			world.publish('CHANNEL_CREATE', [viewer], world.showChannel(channel, viewer.user.id));
		}
	}
	const member = channel.guild_id && world.guilds.get(channel.guild_id)?.members.get(message.author_id);
	world.publish('MESSAGE_CREATE', viewers, (viewer) => {
		const shown = world.showMessage(message, viewer.user.id);
		const { user: _, ...partial } = member ? world.showMember(member) : {};
		return {
			...shown,
			channel_type: channel.type,
			...(channel.guild_id && { guild_id: channel.guild_id }),
			...(member && { member: partial }),
			...(nonce !== undefined && { nonce }),
		};
	});
};

/**
 * validates, stores, and broadcasts a new message (implements `POST /channels/:channel/messages`).
 *
 * @param request incoming route request
 * @param channel destination channel
 * @param messageId optional fixed message ID (e.g. for forum starter messages)
 * @returns serialized message or 429 slowmode `Reply`
 * @throws {ApiError} on permission, block, lock, length, or reference errors
 */
export const send = async (request: Request, channel: Channel, messageId = newId()): Promise<object> => {
	const { world, me, body } = request;
	const allowed = world.permissionsIn(channel, me.user.id);
	const other = channel.type === ChannelType.DM && channel.recipients!.find((id) => id !== me.user.id);
	if (other && (world.isBlocked(other, me.user.id) || world.isBlocked(me.user.id, other))) {
		throw new ApiError(400, 50007, 'Cannot send messages to this user');
	}
	if (channel.type === ChannelType.FORUM || channel.type === ChannelType.CATEGORY) {
		throw new ApiError(400, 50008, 'Cannot send messages in a non-text channel');
	}
	if (!(allowed & (isThread(channel) ? Permission.SEND_MESSAGES_IN_THREADS : Permission.SEND_MESSAGES))) {
		throw missingPermissions();
	}
	if (isThread(channel)) {
		const details = channel.thread_metadata!;
		if (details.locked && !(allowed & Permission.MANAGE_THREADS)) {
			throw new ApiError(400, 160005, 'Thread is locked');
		}
		if (details.archived) {
			details.archived = false;
			world.publish('THREAD_UPDATE', world.viewersOf(channel), (viewer) =>
				world.showChannel(channel, viewer.user.id),
			);
		}
	}

	const pause = (channel.rate_limit_per_user ?? 0) * 1000 - (Date.now() - (me.sentAt.get(channel.id) ?? 0));
	const isExempt =
		allowed & (Permission.BYPASS_SLOWMODE | Permission.MANAGE_MESSAGES | Permission.MANAGE_CHANNELS);
	if (pause > 0 && !isExempt) {
		return new Reply(429, {
			message: 'This action cannot be performed due to slowmode rate limit.',
			code: 20016,
			retry_after: pause / 1000,
		});
	}

	const content = String(body.content ?? '').trim();
	const stickers: string[] = body.sticker_ids ?? [];
	const reference = body.message_reference;
	const forwarded = reference?.type === 1;
	if (!content && !stickers.length && !request.files.length && !body.attachments?.length && !forwarded) {
		throw new ApiError(400, 50006, 'Cannot send an empty message');
	}
	if (content.length > 2000) {
		throw invalidForm('content', 'BASE_TYPE_MAX_LENGTH', 'Must be 2000 or fewer in length.');
	}
	const referenced: Message | undefined =
		reference && world.findMessage(reference.channel_id ?? channel.id, reference.message_id);
	if (reference && !referenced) {
		throw invalidForm('message_reference', 'REPLIES_UNKNOWN_MESSAGE', 'Unknown message');
	}

	const parse: string[] | undefined = body.allowed_mentions?.parse;
	const named = [...content.matchAll(/<@!?(\d+)>/g)].map(([, id]) => id).filter((id) => world.users.has(id));
	const mentions = new Set(!parse || parse.includes('users') ? named : []);
	if (referenced && !forwarded && body.allowed_mentions?.replied_user !== false) {
		mentions.add(referenced.author_id);
	}
	const roles = channel.guild_id ? world.guilds.get(channel.guild_id)!.roles : [];
	const message = world.addMessage(channel, me.user.id, content, {
		id: messageId,
		type: reference && !forwarded ? 19 : 0,
		tts: body.tts ?? false,
		flags: body.flags ?? 0,
		mentions: [...mentions],
		mention_roles: roles.filter((role) => content.includes(`<@&${role.id}>`)).map((role) => role.id),
		mention_everyone: /@(everyone|here)\b/.test(content) && (allowed & Permission.MENTION_EVERYONE) !== 0n,
		attachments: await attach(request, channel),
		sticker_items: stickers.map((id) => ({ id, name: `sticker ${id}`, format_type: 1 })),
		...(referenced && {
			message_reference: {
				type: reference.type ?? 0,
				message_id: referenced.id,
				channel_id: referenced.channel_id,
				...(world.channels.get(referenced.channel_id)?.guild_id && {
					guild_id: world.channels.get(referenced.channel_id)!.guild_id,
				}),
			},
		}),
		...(referenced &&
			forwarded && {
				message_snapshots: [
					{
						message: {
							type: referenced.type,
							content: referenced.content,
							embeds: referenced.embeds,
							attachments: referenced.attachments,
							timestamp: referenced.timestamp,
							edited_timestamp: referenced.edited_timestamp,
							flags: referenced.flags,
							components: referenced.components,
							mentions: referenced.mentions.map((id: string) => world.showUser(id)),
							mention_roles: referenced.mention_roles,
						},
					},
				],
			}),
	});
	if (isThread(channel)) {
		join(world, channel, me.user.id);
	}
	me.sentAt.set(channel.id, Date.now());
	announce(world, channel, message, body.nonce);
	return {
		...world.showMessage(message, me.user.id),
		...(body.nonce !== undefined && { nonce: body.nonce }),
	};
};

/**
 * adds a user to `thread` if not already a member and broadcasts membership updates.
 *
 * @param world mock world
 * @param thread target thread channel
 * @param userId user ID to add
 */
export const join = (world: World, thread: Channel, userId: string): void => {
	const members = thread.threadMembers!;
	if (members.some((member) => member.user_id === userId)) {
		return;
	}
	const joined = { user_id: userId, join_timestamp: timestamp() };
	members.push(joined);
	world.publish('THREAD_MEMBERS_UPDATE', world.viewersOf(thread), {
		id: thread.id,
		guild_id: thread.guild_id,
		member_count: members.length,
		added_members: [{ ...joined, id: thread.id, flags: 1 }],
		member_ids_preview: members.map((member) => member.user_id).slice(0, 8),
	});
	const account = world.accounts.get(userId);
	if (account) {
		world.publish('THREAD_CREATE', [account], world.showChannel(thread, userId));
	}
};

const page = (all: Message[], query: URLSearchParams): Message[] => {
	const limit = Number(query.get('limit') ?? 50);
	if (!(limit >= 1 && limit <= 100)) {
		throw invalidForm('limit', 'NUMBER_TYPE_MAX', 'int value should be between 1 and 100.');
	}
	const before = query.get('before');
	const after = query.get('after');
	const around = query.get('around');
	if (before) {
		return all.filter((message) => isOlder(message.id, before)).slice(-limit);
	}
	if (after) {
		return all.filter((message) => isOlder(after, message.id)).slice(0, limit);
	}
	if (around) {
		const found = all.findIndex((message) => !isOlder(message.id, around));
		const at = found < 0 ? all.length : found;
		return all.slice(Math.max(0, at - Math.floor(limit / 2)), at + Math.ceil(limit / 2));
	}
	return all.slice(-limit);
};

// parses a Unicode emoji (`👍`) or custom emoji (`name:id`)
const emojiOf = (named: string): Emoji => {
	const [, name, id] = /^(.*?)(?::(\d+))?$/s.exec(named)!;
	return { id: id ?? null, name };
};

const changeReaction = (request: Request, userId: string, add: boolean) => {
	const { world, params, query } = request;
	const channel = channelIn(request, add ? Permission.ADD_REACTIONS : 0n);
	const message = messageIn(request, channel);
	const emoji = emojiOf(params.emoji);
	const reaction = message.reactions.find((r) => sameEmoji(r.emoji, emoji));
	const had = reaction?.users.includes(userId) ?? false;
	if (had === add) {
		return;
	}
	if (add) {
		if (reaction) {
			reaction.users.push(userId);
		} else {
			message.reactions.push({ emoji, users: [userId] });
		}
	} else {
		reaction!.users = reaction!.users.filter((id) => id !== userId);
		message.reactions = message.reactions.filter((r) => r.users.length);
	}
	const member = channel.guild_id && world.guilds.get(channel.guild_id)?.members.get(userId);
	world.publish(add ? 'MESSAGE_REACTION_ADD' : 'MESSAGE_REACTION_REMOVE', world.viewersOf(channel), {
		user_id: userId,
		channel_id: channel.id,
		message_id: message.id,
		...(channel.guild_id && { guild_id: channel.guild_id }),
		...(add && { message_author_id: message.author_id }),
		...(add && member && { member: world.showMember(member) }),
		emoji,
		burst: false,
		type: Number(query.get('type') ?? 0),
	});
};

const acknowledge = (world: World, me: Account, channel: Channel, messageId: string, body: any) => {
	const state = world.readStateOf(me, channel);
	const manual = body.manual ?? false;
	if (!manual && isOlder(messageId, state.last_message_id)) {
		return;
	}
	state.last_message_id = messageId;
	state.mention_count = body.mention_count ?? world.unreadMentions(me, channel, messageId);
	state.flags = body.flags ?? state.flags;
	state.last_viewed =
		body.last_viewed ?? state.last_viewed ?? Math.floor(Date.now() / 86_400_000 - DISCORD_EPOCH_DAYS);
	world.publish('MESSAGE_ACK', [me], {
		channel_id: channel.id,
		message_id: messageId,
		manual,
		mention_count: state.mention_count,
		flags: state.flags,
		last_viewed: state.last_viewed,
		version: ++me.version,
	});
};

const pinned = (world: World, channel: Channel) =>
	world
		.messagesIn(channel.id)
		.filter((message) => message.pinned_at)
		.toSorted((a, b) => b.pinned_at!.localeCompare(a.pinned_at!));

const pin = (request: Request, pinning: boolean) => {
	const { world, me } = request;
	const channel = channelIn(request, Permission.MANAGE_MESSAGES);
	const message = messageIn(request, channel);
	message.pinned_at = pinning ? timestamp() : null;
	if (pinning) {
		channel.last_pin_timestamp = message.pinned_at!;
	}
	const viewers = world.viewersOf(channel);
	const { guild_id } = channel;
	world.publish('MESSAGE_UPDATE', viewers, (viewer) => ({
		...world.showMessage(message, viewer.user.id),
		...(guild_id && { guild_id }),
	}));
	world.publish('CHANNEL_PINS_UPDATE', viewers, {
		channel_id: channel.id,
		last_pin_timestamp: pinned(world, channel)[0]?.pinned_at ?? null,
		...(guild_id && { guild_id }),
	});
	if (pinning) {
		const notice = world.addMessage(channel, me.user.id, '', {
			type: 6,
			message_reference: {
				type: 0,
				channel_id: channel.id,
				message_id: message.id,
				...(guild_id && { guild_id }),
			},
		});
		announce(world, channel, notice);
	}
};

const remove = (world: World, channel: Channel, ids: string[]) => {
	const all = world.messagesIn(channel.id);
	world.messages.set(
		channel.id,
		all.filter((message) => !ids.includes(message.id)),
	);
	channel.last_message_id = world.messagesIn(channel.id).at(-1)?.id ?? null;
};

/**
 * registers message, reaction, pin, read-state, attachment, and mention routes.
 *
 * @param router target API router
 */
export const messageRoutes = (router: Router): void => {
	router.on('GET', '/channels/:channel/messages', (request) => {
		const { world, me, query } = request;
		const channel = channelIn(request);
		if (!(world.permissionsIn(channel, me.user.id) & Permission.READ_MESSAGE_HISTORY)) {
			return [];
		}
		return page(world.messagesIn(channel.id), query)
			.toReversed()
			.map((message) => world.showMessage(message, me.user.id));
	});

	router.on('GET', '/channels/:channel/messages/:message', (request) =>
		request.world.showMessage(messageIn(request, channelIn(request)), request.me.user.id),
	);

	router.on('POST', '/channels/:channel/messages', (request) => send(request, channelIn(request)));

	router.on('PATCH', '/channels/:channel/messages/:message', (request) => {
		const { world, me, body } = request;
		const channel = channelIn(request);
		const message = messageIn(request, channel);
		if (message.author_id !== me.user.id) {
			throw new ApiError(403, 50005, 'Cannot edit a message authored by another user');
		}
		if (body.content !== undefined) {
			message.content = String(body.content).trim();
			message.edited_timestamp = timestamp();
			message.mentions = [...message.content.matchAll(/<@!?(\d+)>/g)]
				.map(([, id]) => id)
				.filter((id) => world.users.has(id));
		}
		message.flags = body.flags ?? message.flags;
		if (body.attachments) {
			const kept = new Set(body.attachments.map((attachment: { id: string }) => attachment.id));
			message.attachments = message.attachments.filter((attachment) => kept.has(attachment.id));
		}
		world.publish('MESSAGE_UPDATE', world.viewersOf(channel), (viewer) => ({
			...world.showMessage(message, viewer.user.id),
			...(channel.guild_id && { guild_id: channel.guild_id }),
		}));
		return world.showMessage(message, me.user.id);
	});

	router.on('DELETE', '/channels/:channel/messages/:message', (request) => {
		const { world, me } = request;
		const channel = channelIn(request);
		const message = messageIn(request, channel);
		const isOwn = message.author_id === me.user.id;
		if (
			!isOwn &&
			(isPrivate(channel) || !(world.permissionsIn(channel, me.user.id) & Permission.MANAGE_MESSAGES))
		) {
			throw missingPermissions();
		}
		remove(world, channel, [message.id]);
		world.publish('MESSAGE_DELETE', world.viewersOf(channel), {
			id: message.id,
			channel_id: channel.id,
			...(channel.guild_id && { guild_id: channel.guild_id }),
		});
	});

	router.on('POST', '/channels/:channel/messages/bulk-delete', (request) => {
		const { world, body } = request;
		const channel = channelIn(request, Permission.MANAGE_MESSAGES);
		remove(world, channel, body.messages);
		world.publish('MESSAGE_DELETE_BULK', world.viewersOf(channel), {
			ids: body.messages,
			channel_id: channel.id,
			guild_id: channel.guild_id,
		});
	});

	router.on('POST', '/channels/:channel/messages/:message/ack', ({ body, ...request }) => {
		const channel = channelIn({ body, ...request });
		acknowledge(request.world, request.me, channel, request.params.message, body);
		return { token: null };
	});

	router.on('DELETE', '/channels/:channel/messages/ack', (request) => {
		request.me.readStates.delete(request.params.channel);
	});

	router.on('POST', '/channels/:channel/pins/ack', (request) => {
		const { world, me } = request;
		const channel = channelIn(request);
		const state = world.readStateOf(me, channel);
		state.last_pin_timestamp = timestamp();
		world.publish('CHANNEL_PINS_ACK', [me], {
			channel_id: channel.id,
			timestamp: state.last_pin_timestamp,
			version: ++me.version,
		});
	});

	router.on('POST', '/read-states/ack-bulk', ({ world, me, body }) => {
		for (const { channel_id, message_id, read_state_type = 0 } of body.read_states) {
			const channel = world.channels.get(channel_id);
			if (channel && !read_state_type && world.canView(channel, me.user.id)) {
				acknowledge(world, me, channel, message_id, {});
			}
		}
	});

	router.on('POST', '/channels/:channel/typing', (request) => {
		const { world, me } = request;
		const channel = channelIn(request);
		const member = channel.guild_id && world.guilds.get(channel.guild_id)?.members.get(me.user.id);
		const others = world.viewersOf(channel).filter((viewer) => viewer !== me);
		world.publish('TYPING_START', others, {
			user_id: me.user.id,
			channel_id: channel.id,
			timestamp: Math.floor(Date.now() / 1000),
			...(channel.guild_id && { guild_id: channel.guild_id }),
			...(member && { member: world.showMember(member) }),
		});
		return new Reply(204);
	});

	// the first starts an upload, whose file then goes to another host
	router.on('POST', '/channels/:channel/attachments', (request) => {
		channelIn(request, Permission.ATTACH_FILES);
		return {
			attachments: request.body.files.map((file: { id: string; filename: string }) => {
				const name = `uploads/${newId()}/${file.filename.replace(/[^\w.-]+/g, '_')}`;
				return {
					id: Number(file.id),
					upload_filename: name,
					upload_url: `${UPLOADS}/${name}?upload_id=mock`,
				};
			}),
		};
	});
	router.on('POST', '/attachments/refresh-urls', ({ body }) => ({
		refreshed_urls: body.attachment_urls.map((url: string) => ({ original: url, refreshed: url })),
	}));

	// clients ask for media that wasn't scanned yet. the result comes as an update to the message
	router.on('PATCH', '/channels/:channel/explicit-media', (request) => {
		const { world, body } = request;
		const channel = channelIn(request);
		for (const id of body.message_ids as string[]) {
			const message = world.findMessage(channel.id, id);
			const media = [...(message?.attachments ?? []), ...(message?.embeds ?? [])] as Record<
				string,
				unknown
			>[];
			const unscanned = media.filter((item) => item.content_scan_version === undefined);
			for (const item of unscanned) {
				item.content_scan_version = SCAN_VERSION;
			}
			if (message && unscanned.length) {
				world.publish('MESSAGE_UPDATE', world.viewersOf(channel), (viewer) => ({
					...world.showMessage(message, viewer.user.id),
					...(channel.guild_id && { guild_id: channel.guild_id }),
				}));
			}
		}
		return new Reply(204);
	});

	// #region reactions

	router.on('PUT', '/channels/:channel/messages/:message/reactions/:emoji/@me', (request) =>
		changeReaction(request, request.me.user.id, true),
	);
	// clients put the kind of reaction in the path when they remove one
	for (const path of ['@me', ':type/@me']) {
		router.on('DELETE', `/channels/:channel/messages/:message/reactions/:emoji/${path}`, (request) =>
			changeReaction(request, request.me.user.id, false),
		);
	}
	for (const path of [':user', ':type/:user']) {
		router.on('DELETE', `/channels/:channel/messages/:message/reactions/:emoji/${path}`, (request) => {
			channelIn(request, Permission.MANAGE_MESSAGES);
			changeReaction(request, request.params.user, false);
		});
	}
	router.on('DELETE', '/channels/:channel/messages/:message/reactions', (request) => {
		const { world } = request;
		const channel = channelIn(request, Permission.MANAGE_MESSAGES);
		const message = messageIn(request, channel);
		message.reactions = [];
		world.publish('MESSAGE_REACTION_REMOVE_ALL', world.viewersOf(channel), {
			channel_id: channel.id,
			message_id: message.id,
			...(channel.guild_id && { guild_id: channel.guild_id }),
		});
	});
	router.on('GET', '/channels/:channel/messages/:message/reactions/:emoji', (request) => {
		const { world, params, query } = request;
		const message = messageIn(request, channelIn(request));
		const emoji = emojiOf(params.emoji);
		const users = message.reactions.find((r) => sameEmoji(r.emoji, emoji))?.users ?? [];
		return users
			.toSorted(byAge)
			.filter((id) => isOlder(query.get('after') ?? '0', id))
			.slice(0, Number(query.get('limit') ?? 25))
			.map((id) => world.showUser(id));
	});

	// #endregion

	// #region pins

	router.on('GET', '/channels/:channel/messages/pins', (request) => {
		const { world, me, query } = request;
		const before = query.get('before');
		const limit = Number(query.get('limit') ?? 50);
		const found = pinned(world, channelIn(request)).filter((m) => !before || m.pinned_at! < before);
		return {
			items: found.slice(0, limit).map((message) => ({
				pinned_at: message.pinned_at,
				message: world.showMessage(message, me.user.id),
			})),
			has_more: found.length > limit,
		};
	});
	router.on('GET', '/channels/:channel/pins', (request) =>
		pinned(request.world, channelIn(request)).map((message) =>
			request.world.showMessage(message, request.me.user.id),
		),
	);
	for (const path of ['messages/pins', 'pins']) {
		router.on('PUT', `/channels/:channel/${path}/:message`, (request) => pin(request, true));
		router.on('DELETE', `/channels/:channel/${path}/:message`, (request) => pin(request, false));
	}

	// #endregion

	// #region finding messages

	router.on('GET', '/users/@me/mentions', ({ world, me, query }) => {
		const before = query.get('before') ?? idAt(new Date(Date.now() + 60_000));
		return [...world.channels.values()]
			.filter((channel) => !isPrivate(channel) && world.canView(channel, me.user.id))
			.flatMap((channel) =>
				world.messagesIn(channel.id).filter((message) => world.mentionsUser(message, channel, me.user.id)),
			)
			.filter((message) => isOlder(message.id, before))
			.toSorted((a, b) => byAge(b.id, a.id))
			.slice(0, Number(query.get('limit') ?? 25))
			.map((message) => ({
				...world.showMessage(message, me.user.id),
				guild_id: world.channels.get(message.channel_id)!.guild_id,
			}));
	});

	router.on('GET', '/users/@me/saved-messages', ({ world, me }) => ({
		results: me.savedMessages.map((saved) => {
			const message = world.findMessage(saved.channel_id, saved.message_id);
			return {
				message: message ? world.showMessage(message, me.user.id) : null,
				save_data: {
					...saved,
					guild_id: world.channels.get(saved.channel_id)?.guild_id,
					author_summary: '',
					channel_summary: '',
					message_summary: '',
					notes: '',
					due_at: null,
				},
			};
		}),
	}));
	router.on('PUT', '/users/@me/saved-messages/:channel/:message', (request) => {
		const message = messageIn(request, channelIn(request));
		request.me.savedMessages.push({
			channel_id: message.channel_id,
			message_id: message.id,
			saved_at: timestamp(),
		});
	});
	router.on('DELETE', '/users/@me/saved-messages/:channel/:message', ({ me, params }) => {
		me.savedMessages = me.savedMessages.filter((saved) => saved.message_id !== params.message);
	});

	router.on('POST', '/channels/:channel/messages/:message/crosspost', (request) => {
		const message = messageIn(request, channelIn(request));
		message.flags |= 1;
		return request.world.showMessage(message, request.me.user.id);
	});

	// #endregion
};
