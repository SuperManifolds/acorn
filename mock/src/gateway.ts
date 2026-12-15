// the gateway: signing in, resuming, and what clients ask for over it

import { randomUUID } from 'node:crypto';
import type { IncomingMessage } from 'node:http';
import type { Duplex } from 'node:stream';

import type { Traffic } from './traffic.ts';
import { type Compression, type Socket, acceptWebSocket } from './websocket.ts';
import { murmur3 } from './world/hash.ts';
import { byAge } from './world/ids.ts';
import { SCAN_VERSION } from './world/media.ts';
import { type Account, ChannelType, type Guild } from './world/types.ts';
import { type World, isPrivate } from './world/world.ts';

const Op = {
	DISPATCH: 0,
	HEARTBEAT: 1,
	IDENTIFY: 2,
	PRESENCE_UPDATE: 3,
	VOICE_STATE_UPDATE: 4,
	VOICE_SERVER_PING: 5,
	RESUME: 6,
	RECONNECT: 7,
	REQUEST_GUILD_MEMBERS: 8,
	INVALID_SESSION: 9,
	HELLO: 10,
	HEARTBEAT_ACK: 11,
	CALL_CONNECT: 13,
	GUILD_SUBSCRIPTIONS: 14,
	REQUEST_LAST_MESSAGES: 34,
	GUILD_SUBSCRIPTIONS_BULK: 37,
	QOS_HEARTBEAT: 40,
	UPDATE_TIME_SPENT_SESSION: 41,
	REQUEST_CHANNEL_INFO: 43,
} as const;

// maximum events buffered per session for `RESUME` replay
const REPLAYED = 1_000;

interface Session {
	id: string;
	account: Account;
	seq: number;
	/** the latest events, for resuming */
	sent: { s: number; t: string; d: object }[];
	/** nothing while the client is away */
	socket: Socket | undefined;
	/** member lists the client looks at: ranges of rows, by channel ID */
	lists: Map<string, [number, number][]>;
}

const compressionOf = (url: string): Compression | undefined => {
	const compression = new URL(url, 'wss://gateway.discord.gg').searchParams.get('compress') ?? 'none';
	return compression === 'none' || compression === 'zstd-stream' || compression === 'zlib-stream'
		? compression
		: undefined;
};

/** mock Discord WebSocket gateway handling identify, resume, presence, and member lists */
export class Gateway {
	readonly #world: World;
	readonly #traffic: Traffic;
	readonly #sessions = new Map<string, Session>();

	/**
	 * creates a gateway and wires `world.deliver` to dispatch events to connected sessions.
	 *
	 * @param world shared mock state
	 * @param traffic traffic recorder
	 */
	constructor(world: World, traffic: Traffic) {
		this.#world = world;
		this.#traffic = traffic;
		world.deliver = (account, event, data) => {
			for (const session of this.#sessionsOf(account)) {
				this.#dispatch(session, event, data);
			}
		};
	}

	/**
	 * upgrades an incoming gateway WebSocket request and sends `HELLO`.
	 *
	 * @param req HTTP upgrade request
	 * @param stream underlying socket stream
	 */
	accept(req: IncomingMessage, stream: Duplex): void {
		const compression = compressionOf(req.url!);
		if (!compression) {
			stream.destroy();
			return;
		}
		let session: Session | undefined;
		const socket = acceptWebSocket(
			req,
			stream,
			compression,
			(data) => {
				let payload: { op: number; d: any };
				try {
					payload = JSON.parse(data.toString());
				} catch {
					socket.close(4002, 'Error while decoding payload.');
					return;
				}
				if (payload.op === Op.IDENTIFY || payload.op === Op.RESUME) {
					session = this.#start(socket, payload);
				} else {
					this.#receive(session, socket, payload);
				}
			},
			(code) => {
				if (session?.socket === socket) {
					session.socket = undefined;
					// these two codes say the client is done. after any other it may resume
					if (code === 1000 || code === 1001) {
						this.#end(session);
					}
				}
			},
		);
		socket.send({ op: Op.HELLO, d: { heartbeat_interval: 41_250, _trace: ['["mock"]'] } });
	}

	/**
	 * checks whether an account has an active gateway socket.
	 *
	 * @param account target account
	 * @returns whether at least one session is currently connected
	 */
	isConnected(account: Account): boolean {
		return this.#sessionsOf(account).some((session) => session.socket);
	}

	/**
	 * drops an account's gateway connections, simulating a Discord reconnect.
	 *
	 * @param account target account
	 * @param resumable whether the client can resume rather than re-identify
	 */
	disconnect(account: Account, resumable: boolean): void {
		for (const session of this.#sessionsOf(account)) {
			const { socket } = session;
			session.socket = undefined;
			if (!resumable) {
				this.#sessions.delete(session.id);
			}
			socket?.send({ op: Op.RECONNECT, d: null });
			socket?.close(4000, 'Unknown error.');
		}
	}

	#sessionsOf(account: Account): Session[] {
		return [...this.#sessions.values()].filter((session) => session.account === account);
	}

	#end(session: Session): void {
		const { account } = session;
		this.#sessions.delete(session.id);
		if (!this.#sessionsOf(account).length) {
			this.setPresence(account, 'offline', []);
		}
	}

	// #region sending

	#dispatch(session: Session, t: string, d: object): void {
		const s = ++session.seq;
		session.sent.push({ s, t, d });
		if (session.sent.length > REPLAYED) {
			session.sent.shift();
		}
		this.#send(session, { op: Op.DISPATCH, t, s, d });
	}

	#send(session: Session, payload: { op: number; t?: string; s?: number; d: object }): void {
		session.socket?.send(payload);
		this.#traffic.add({
			kind: 'gateway',
			direction: 'sent',
			account: session.account.label,
			op: payload.op,
			event: payload.t,
			handled: true,
			data: payload.d,
		});
	}

	// #endregion

	// #region signing in

	#start(socket: Socket, { op, d }: { op: number; d: any }): Session | undefined {
		const account = this.#world.accountOf(d?.token);
		this.#traffic.add({
			kind: 'gateway',
			direction: 'received',
			account: account?.label ?? null,
			op,
			handled: true,
			data: { ...d, token: undefined },
		});
		if (!account) {
			socket.close(4004, 'Authentication failed.');
			return undefined;
		}

		if (op === Op.RESUME) {
			const session = this.#sessions.get(d.session_id);
			const oldest = session?.sent[0]?.s ?? 0;
			if (session?.account !== account || d.seq > session.seq || d.seq < oldest - 1) {
				socket.send({ op: Op.INVALID_SESSION, d: false });
				return undefined;
			}
			session.socket?.close(4000, 'Unknown error.');
			session.socket = socket;
			for (const { s, t, d: data } of session.sent) {
				if (s > d.seq) {
					this.#send(session, { op: Op.DISPATCH, t, s, d: data });
				}
			}
			this.#dispatch(session, 'RESUMED', { _trace: ['["mock"]'] });
			return session;
		}

		const session: Session = {
			id: randomUUID().replaceAll('-', ''),
			account,
			seq: 0,
			sent: [],
			socket,
			lists: new Map(),
		};
		const ready = this.#ready(session);
		const supplemental = this.#readySupplemental(account);
		this.#sessions.set(session.id, session);
		this.#dispatch(session, 'READY', ready);
		this.#dispatch(session, 'READY_SUPPLEMENTAL', supplemental);

		const { status, activities } = d.presence ?? {};
		this.setPresence(account, status && status !== 'unknown' ? status : 'online', activities ?? []);
		return session;
	}

	#ready(session: Session): object {
		const world = this.#world;
		const { account } = session;
		const userId = account.user.id;
		const guilds = world.guildsOf(userId);
		const dms = world.dmsOf(userId).filter((dm) => !account.closedDms.has(dm.id));

		const known = new Set([userId, ...account.relationships.keys(), ...dms.flatMap((dm) => dm.recipients!)]);
		const states = [...account.readStates].filter(([channelId]) => world.channels.has(channelId));
		return {
			_trace: ['["mock"]'],
			v: 9,
			user: world.showSelf(account),
			user_settings_proto: account.settings.get(1) ?? '',
			notification_settings: { flags: 0 },
			user_guild_settings: {
				entries: [...account.guildSettings.values()],
				partial: false,
				version: account.version,
			},
			read_state: {
				entries: states.map(([channelId, state]) => world.showReadState(channelId, state)),
				partial: false,
				version: account.version,
			},
			guilds: guilds.map((guild) => world.showGuild(guild, account)),
			guild_join_requests: [],
			relationships: [...account.relationships.keys()].map((id) => world.showRelationship(account, id)),
			game_relationships: [],
			friend_suggestion_count: 0,
			private_channels: dms.map((dm) => world.showChannel(dm, userId, true)),
			connected_accounts: [],
			presences: [],
			merged_members: guilds.map((guild) => this.#bareMembers(guild, [userId])),
			users: [...known].map((id) => world.showUser(id)),
			linked_users: [],
			session_id: session.id,
			session_type: 'normal',
			sessions: [this.#showSession(session)],
			static_client_session_id: randomUUID(),
			auth_session_id_hash: 'mock',
			analytics_token: 'mock',
			auth: { authenticator_types: [] },
			country_code: 'US',
			geo_ordered_rtc_regions: ['mock'],
			consents: { personalization: { consented: false } },
			tutorial: null,
			resume_gateway_url: 'wss://gateway.discord.gg',
			api_code_version: 1,
			experiments: [],
			guild_experiments: [],
			apex_experiments: {
				assignments: {
					1: {
						[userId]: {
							evaluation_id: 'mock',
							// the name's hash, the variant, flags and a revision
							assignments: [...account.experiments].map(([name, variant]) => [murmur3(name), variant, 0, 1]),
						},
					},
				},
			},
			explicit_content_scan_version: SCAN_VERSION,
		};
	}

	#readySupplemental(account: Account): object {
		const world = this.#world;
		const guilds = world.guildsOf(account.user.id);
		const friends = [...account.relationships].filter(([, { type }]) => type === 1).map(([id]) => id);
		const isOnline = (userId: string) => world.showPresence(userId).status !== 'offline';
		const flat = (userId: string) => {
			const { user, ...presence } = world.showPresence(userId);
			return { ...presence, user_id: user.id };
		};
		return {
			guilds: guilds.map((guild) => ({
				id: guild.id,
				voice_states: [...world.voiceStates.values()]
					.filter((state) => state.guild_id === guild.id)
					.map((state) => world.showVoiceState(state)),
				activity_instances: [],
			})),
			merged_members: guilds.map((guild) => this.#bareMembers(guild, friends)),
			merged_presences: {
				friends: friends.filter(isOnline).map(flat),
				guilds: guilds.map((guild) =>
					friends.filter((id) => guild.members.has(id) && isOnline(id)).map(flat),
				),
			},
			lazy_private_channels: [],
			disclose: [],
			game_invites: [],
		};
	}

	// members without nested user objects, which READY sends separately in `users`
	#bareMembers(guild: Guild, userIds: string[]): object[] {
		return userIds.flatMap((id) => guild.members.get(id) ?? []);
	}

	#showSession({ id, account }: Session): object {
		return {
			session_id: id,
			status: account.status === 'offline' ? 'online' : account.status,
			activities: account.activities,
			client_info: { client: 'desktop', os: 'linux', version: 0 },
			active: true,
		};
	}

	// #endregion

	// #region receiving

	#receive(session: Session | undefined, socket: Socket, { op, d }: { op: number; d: any }): void {
		const log = (handled: boolean) =>
			this.#traffic.add({
				kind: 'gateway',
				direction: 'received',
				account: session?.account.label ?? null,
				op,
				handled,
				data: d,
			});
		if (op === Op.HEARTBEAT || op === Op.QOS_HEARTBEAT) {
			log(true);
			socket.send({ op: Op.HEARTBEAT_ACK });
			return;
		}
		if (!session) {
			log(true);
			socket.close(4003, 'Not authenticated.');
			return;
		}

		const world = this.#world;
		switch (op) {
			case Op.PRESENCE_UPDATE: {
				this.setPresence(session.account, d.status, d.activities ?? []);
				break;
			}
			case Op.VOICE_STATE_UPDATE: {
				this.#moveVoice(session, d);
				break;
			}
			case Op.REQUEST_GUILD_MEMBERS: {
				this.#sendMembers(session, d);
				break;
			}
			case Op.GUILD_SUBSCRIPTIONS: {
				this.#subscribe(session, d.guild_id, d);
				break;
			}
			case Op.GUILD_SUBSCRIPTIONS_BULK: {
				for (const [guildId, subscription] of Object.entries(d.subscriptions ?? {})) {
					this.#subscribe(session, guildId, subscription as object);
				}
				break;
			}
			case Op.REQUEST_LAST_MESSAGES: {
				const channels = (d.channel_ids as string[]).flatMap((id) => world.channels.get(id) ?? []);
				this.#dispatch(session, 'LAST_MESSAGES', {
					guild_id: d.guild_id,
					messages: channels
						.filter((channel) => world.canView(channel, session.account.user.id))
						.flatMap((channel) => world.messagesIn(channel.id).slice(-1))
						.map((message) => world.showMessage(message, session.account.user.id)),
				});
				break;
			}
			case Op.REQUEST_CHANNEL_INFO: {
				this.#dispatch(session, 'CHANNEL_INFO', {
					guild_id: d.guild_id,
					channels: world
						.channelsOf(d.guild_id)
						.filter((channel) => channel.type === ChannelType.VOICE)
						.filter((channel) => world.canView(channel, session.account.user.id))
						.map(({ id }) => ({ id, status: null, voice_start_time: null })),
				});
				break;
			}
			case Op.VOICE_SERVER_PING:
			case Op.CALL_CONNECT:
			case Op.UPDATE_TIME_SPENT_SESSION: {
				break;
			}
			default: {
				log(false);
				return;
			}
		}
		log(true);
	}

	/**
	 * updates an account's presence and broadcasts changes to watchers and member lists.
	 *
	 * @param account target account
	 * @param status presence status
	 * @param activities active activity objects
	 */
	setPresence(account: Account, status: string, activities: object[]): void {
		const userId = account.user.id;
		const world = this.#world;
		const before = JSON.stringify(world.showPresence(userId));
		account.status = status;
		account.activities = activities;
		const presence = world.showPresence(userId);
		if (JSON.stringify(presence) === before) {
			return;
		}
		const sessions = this.#sessionsOf(account);
		world.publish(
			'SESSIONS_REPLACE',
			[account],
			sessions.map((session) => this.#showSession(session)),
		);
		const watchers = world.watchersOf(userId);
		world.publish('PRESENCE_UPDATE', watchers, (watcher) => {
			const guild = world.guildsOf(userId).find((g) => g.members.has(watcher.user.id));
			const isFriend = watcher.relationships.get(userId)?.type === 1;
			return { ...presence, ...(guild && !isFriend && { guild_id: guild.id }) };
		});
		for (const guild of world.guildsOf(userId)) {
			this.refreshMemberLists(guild.id);
		}
	}

	#moveVoice(session: Session, d: any): void {
		const world = this.#world;
		const userId = session.account.user.id;
		const before = world.voiceStates.get(userId);
		if (!d.channel_id && !before) {
			return;
		}
		const state = {
			user_id: userId,
			guild_id: d.guild_id ?? null,
			channel_id: d.channel_id,
			session_id: session.id,
			self_mute: d.self_mute ?? false,
			self_deaf: d.self_deaf ?? false,
			self_video: d.self_video ?? false,
		};
		if (d.channel_id) {
			world.voiceStates.set(userId, state);
		} else {
			world.voiceStates.delete(userId);
		}
		const channel = world.channels.get(d.channel_id ?? before?.channel_id);
		if (channel) {
			// leaving is an update without a channel, sent to the server that was left
			const shown = { ...world.showVoiceState(state), guild_id: channel.guild_id ?? null };
			world.publish('VOICE_STATE_UPDATE', world.viewersOf(channel), shown);
		}
	}

	#sendMembers(session: Session, d: any): void {
		const world = this.#world;
		for (const guildId of [d.guild_id].flat() as string[]) {
			const guild = world.guilds.get(guildId);
			if (!guild?.members.has(session.account.user.id)) {
				continue;
			}
			const asked: string[] | undefined = d.user_ids && [d.user_ids].flat();
			const query = String(d.query ?? '').toLowerCase();
			const matches = (userId: string, nick: string | null) => {
				const user = world.users.get(userId);
				return [nick, user?.username, user?.global_name].some((name) =>
					name?.toLowerCase().startsWith(query),
				);
			};
			const found = asked
				? asked.flatMap((id) => guild.members.get(id) ?? [])
				: [...guild.members.values()]
						.filter((member) => matches(member.user_id, member.nick))
						.slice(0, d.limit || undefined);
			this.#dispatch(session, 'GUILD_MEMBERS_CHUNK', {
				guild_id: guildId,
				members: found.map((member) => world.showMember(member)),
				not_found: asked?.filter((id) => !guild.members.has(id)) ?? [],
				chunk_index: 0,
				chunk_count: 1,
				...(d.nonce && { nonce: d.nonce }),
				...(d.presences && { presences: found.map((member) => world.showPresence(member.user_id)) }),
			});
		}
	}

	// #endregion

	// #region member lists

	#subscribe(session: Session, guildId: string, d: { channels?: Record<string, [number, number][]> }): void {
		const world = this.#world;
		if (!d.channels) {
			return;
		}
		// a server's subscriptions replace the ones before
		for (const channelId of session.lists.keys()) {
			if (world.channels.get(channelId)?.guild_id === guildId) {
				session.lists.delete(channelId);
			}
		}
		for (const [channelId, ranges] of Object.entries(d.channels)) {
			const channel = world.channels.get(channelId);
			if (channel && !isPrivate(channel) && world.canView(channel, session.account.user.id)) {
				session.lists.set(channelId, ranges);
				this.#sendList(session, channelId);
			}
		}
	}

	#sendList(session: Session, channelId: string): void {
		const world = this.#world;
		const channel = world.channels.get(channelId)!;
		const { groups, rows, online } = world.memberList(channel);
		this.#dispatch(session, 'GUILD_MEMBER_LIST_UPDATE', {
			guild_id: channel.guild_id,
			id: world.memberListId(channel),
			member_count: rows.length - groups.length,
			online_count: online,
			groups,
			ops: session.lists.get(channelId)!.map(([from, to]) => ({
				op: 'SYNC',
				range: [from, to],
				items: rows.slice(from, to + 1),
			})),
		});
	}

	/**
	 * re-syncs subscribed member lists for a guild.
	 *
	 * @param guildId server ID
	 */
	refreshMemberLists(guildId: string): void {
		for (const session of this.#sessions.values()) {
			for (const channelId of [...session.lists.keys()].toSorted(byAge)) {
				const channel = this.#world.channels.get(channelId);
				if (!channel || !this.#world.canView(channel, session.account.user.id)) {
					session.lists.delete(channelId);
				} else if (channel.guild_id === guildId) {
					this.#sendList(session, channelId);
				}
			}
		}
	}

	// #endregion
}
