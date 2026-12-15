// finds what a request names, if the account may use it

import { type Request, missingAccess, missingPermissions, unknown } from '../router.ts';
import { Permission, permissionsOf } from '../world/permissions.ts';
import type { Channel, Guild, Message } from '../world/types.ts';

/**
 * resolves `:channel` from a request and verifies `VIEW_CHANNEL` plus `needed` permissions.
 *
 * @param request incoming route request
 * @param needed extra required permission bits beyond `VIEW_CHANNEL`
 * @returns matching channel
 * @throws {ApiError} if the channel doesn't exist or the account lacks required permissions
 */
export const channelIn = ({ world, me, params }: Request, needed = 0n): Channel => {
	const channel = world.channels.get(params.channel);
	if (!channel) {
		throw unknown('Channel');
	}
	const allowed = world.permissionsIn(channel, me.user.id);
	if (!(allowed & Permission.VIEW_CHANNEL)) {
		throw missingAccess();
	}
	if ((allowed & needed) !== needed) {
		throw missingPermissions();
	}
	return channel;
};

/**
 * resolves `:message` within `channel`.
 *
 * @param request incoming route request
 * @param channel channel expected to contain the message
 * @returns matching message
 * @throws {ApiError} if the channel has no such message
 */
export const messageIn = ({ world, params }: Request, channel: Channel): Message => {
	const message = world.findMessage(channel.id, params.message);
	if (!message) {
		throw unknown('Message');
	}
	return message;
};

/**
 * resolves `:guild` from a request and verifies membership plus `needed` server permissions.
 *
 * @param request incoming route request
 * @param needed required guild-level permission bits
 * @returns matching guild
 * @throws {ApiError} if the guild doesn't exist, the account isn't a member, or permissions are missing
 */
export const guildIn = ({ world, me, params }: Request, needed = 0n): Guild => {
	const guild = world.guilds.get(params.guild);
	if (!guild) {
		throw unknown('Guild');
	}
	if (!guild.members.has(me.user.id)) {
		throw missingAccess();
	}
	if ((permissionsOf(guild, me.user.id) & needed) !== needed) {
		throw missingPermissions();
	}
	return guild;
};
