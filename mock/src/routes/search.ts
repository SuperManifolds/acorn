import { type Request, type Router, missingAccess } from '../router.ts';
import { byAge, isOlder } from '../world/ids.ts';
import { Permission } from '../world/permissions.ts';
import type { Channel, Message } from '../world/types.ts';
import { isThread } from '../world/world.ts';

import { channelIn, guildIn } from './access.ts';

const PAGE = 25;

type Filters = (name: string) => string[];

const KINDS: Record<string, (message: Message) => unknown> = {
	link: (m) => /https?:\/\//.test(m.content),
	embed: (m) => m.embeds.length,
	file: (m) => m.attachments.length,
	image: (m) => m.attachments.some((a) => a.content_type?.startsWith('image/')),
	video: (m) => m.attachments.some((a) => a.content_type?.startsWith('video/')),
	sound: (m) => m.attachments.some((a) => a.content_type?.startsWith('audio/')),
	sticker: (m) => m.sticker_items.length,
	snapshot: (m) => m.message_snapshots?.length,
	poll: () => false,
};

const matches = (message: Message, filters: Filters): boolean => {
	const any = (name: string, test: (value: string) => unknown) => {
		const values = filters(name);
		return !values.length || values.some(test);
	};
	const words = filters('content').join(' ').toLowerCase().split(/\s+/).filter(Boolean);
	const content = message.content.toLowerCase();
	return (
		words.every((word) => content.includes(word)) &&
		any('contents', (text) => content.includes(text.toLowerCase())) &&
		any('author_id', (id) => message.author_id === id) &&
		any('mentions', (id) => message.mentions.includes(id)) &&
		any('mentions_role_id', (id) => message.mention_roles.includes(id)) &&
		any('mention_everyone', (value) => message.mention_everyone === (value === 'true')) &&
		any('pinned', (value) => (message.pinned_at !== null) === (value === 'true')) &&
		any('has', (kind) =>
			kind.startsWith('-') ? !KINDS[kind.slice(1)]?.(message) : KINDS[kind]?.(message),
		) &&
		any('attachment_filename', (name) => message.attachments.some((a) => a.filename.includes(name))) &&
		any('attachment_extension', (type) => message.attachments.some((a) => a.filename.endsWith(`.${type}`))) &&
		any('min_id', (id) => isOlder(id, message.id)) &&
		any('max_id', (id) => isOlder(message.id, id))
	);
};

// `withRestricted` requests age-restricted channels, which are still only returned to adult accounts
const search = ({ world, me }: Request, channels: Channel[], filters: Filters, withRestricted: boolean) => {
	const searched = channels.filter(
		(channel) =>
			world.permissionsIn(channel, me.user.id) & Permission.READ_MESSAGE_HISTORY &&
			((withRestricted && me.age === 'adult') || !world.isAgeRestricted(channel)),
	);
	const found = searched
		.flatMap((channel) => world.messagesIn(channel.id))
		.filter((message) => matches(message, filters))
		.toSorted((a, b) => byAge(b.id, a.id));
	if (filters('sort_order')[0] === 'asc') {
		found.reverse();
	}
	const after = filters('cursor')[0];
	const start = after
		? found.findIndex((message) => message.id === after) + 1
		: Number(filters('offset')[0] ?? 0);
	const page = found.slice(start, start + Number(filters('limit')[0] ?? PAGE));
	const used = searched.filter((channel) => page.some((message) => message.channel_id === channel.id));
	const threads = used.filter(isThread).map((thread) => world.showChannel(thread, me.user.id));
	return {
		total_results: found.length,
		messages: page.map((message) => {
			const { reactions: _, ...shown } = world.showMessage(message, me.user.id);
			return [{ ...shown, hit: true }];
		}),
		channels: used
			.filter((channel) => !isThread(channel))
			.map((channel) => world.showChannel(channel, me.user.id)),
		...(threads.length && { threads, members: threads.flatMap((thread) => thread.member ?? []) }),
		...(page.length && { cursor: { type: 'timestamp', timestamp: page.at(-1)!.id } }),
	};
};

const fromQuery = (request: Request, channels: Channel[]) => {
	const { cursor: _, ...found } = search(
		request,
		channels,
		(name) => request.query.getAll(name),
		request.query.get('include_nsfw') === 'true',
	);
	return { analytics_id: 'mock', doing_deep_historical_index: false, ...found };
};

// tabbed search endpoint used by desktop/mobile clients
const fromTabs = (request: Request, channels: Channel[]) => {
	const wanted: string[] | undefined = request.body.channel_ids;
	const searched = wanted?.length
		? channels.filter((c) => wanted.includes(c.id) || (isThread(c) && wanted.includes(c.parent_id!)))
		: channels;
	const tabs = Object.entries(request.body.tabs as Record<string, any>).map(([name, tab]) => {
		const filters = (filter: string) => {
			const value = filter === 'cursor' ? tab.cursor?.timestamp : tab[filter];
			return value == null ? [] : [value].flat().map(String);
		};
		return [name, search(request, searched, filters, request.body.include_nsfw === true)];
	});
	return { analytics_id: 'mock', doing_deep_historical_index: false, tabs: Object.fromEntries(tabs) };
};

/**
 * registers message search routes (classic query search and tabbed search).
 *
 * @param router target API router
 */
export const searchRoutes = (router: Router): void => {
	const inGuild = (request: Request) => {
		const guild = guildIn(request);
		const all = [...request.world.channelsOf(guild.id), ...request.world.threadsOf(guild.id)];
		const wanted = request.query.getAll('channel_id');
		if (wanted.some((id) => !all.some((channel) => channel.id === id))) {
			throw missingAccess();
		}
		return wanted.length
			? all.filter((c) => wanted.includes(c.id) || (isThread(c) && wanted.includes(c.parent_id!)))
			: all;
	};
	const inDms = ({ world, me }: Request) => world.dmsOf(me.user.id);

	router.on('GET', '/guilds/:guild/messages/search', (request) => fromQuery(request, inGuild(request)));
	router.on('GET', '/channels/:channel/messages/search', (request) =>
		fromQuery(request, [channelIn(request)]),
	);
	router.on('POST', '/guilds/:guild/messages/search/tabs', (request) => fromTabs(request, inGuild(request)));
	router.on('POST', '/channels/:channel/messages/search/tabs', (request) =>
		fromTabs(request, [channelIn(request)]),
	);
	router.on('POST', '/users/@me/messages/search/tabs', (request) => fromTabs(request, inDms(request)));
};
