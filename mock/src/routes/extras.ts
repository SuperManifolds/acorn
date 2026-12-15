// what clients ask for besides chatting: the shop, quests, billing and the like. nobody here has any of it, so these
// answer as Discord does for an account with nothing

import { Reply, type Router, unknown } from '../router.ts';

// empty responses matching Discord's schema for features unused in tests
const EMPTY: Record<string, unknown> = {
	'/activities/shelf': { activities: [], applications: [], assets: {} },
	'/applications/detectable': [],
	'/applications/public': [],
	'/auth/sessions': { user_sessions: [] },
	'/collectibles-categories/v2': { categories: [] },
	'/collectibles-shop': { shop_blocks: [], categories: [] },
	'/content-inventory/users/@me': {
		request_id: 'mock',
		entries: [],
		unranked_game_entries: [],
		entries_hash: 'mock',
		expired_at: '2100-01-01T00:00:00.000000+00:00',
		refresh_stale_inbox_after_ms: 1_800_000,
		refresh_token: 'mock',
		wait_ms_until_next_fetch: 1_800_000,
	},
	'/discoverable-guilds': { total: 0, guilds: [], offset: 0, limit: 48 },
	'/discovery/categories': [],
	'/experiments': { assignments: [], guild_experiments: [] },
	'/family-center/@me': { linked_users: [], teen_audit_log: null, users: [] },
	'/games': [],
	'/games/detectable/exclusions': { executables: [], patterns: [] },
	'/gifs/search': [],
	'/gifs/suggest': [],
	'/gifs/trending': { categories: [], gifs: [] },
	'/gifs/trending-gifs': [],
	'/gifs/trending-search': [],
	'/guilds/:guild/application-command-index': {
		applications: [],
		application_commands: [],
		version: '1',
	},
	'/guilds/:guild/entitlements': [],
	'/guilds/:guild/integrations': [],
	'/guilds/:guild/new-member-welcome': {
		guild_id: null,
		enabled: false,
		welcome_message: null,
		new_member_actions: [],
		resource_channels: [],
	},
	'/guilds/:guild/powerups': [],
	'/guilds/:guild/premium/subscriptions': [],
	'/guilds/:guild/scheduled-events': [],
	'/guilds/:guild/soundboard-sounds': { items: [] },
	'/guilds/:guild/top-emojis': { items: [] },
	'/guilds/:guild/webhooks': [],
	'/channels/:channel/webhooks': [],
	'/channels/:channel/application-command-index': {
		applications: [],
		application_commands: [],
		version: '1',
	},
	'/oauth2/tokens': [],
	'/partner-sdk/storefront-config': {
		promotional_sku_ids: [],
		promotion_end_datetime: null,
		storefronts: [],
		announcement_modal_config: null,
	},
	'/promotions': [],
	'/quests/@me': {
		quests: [],
		excluded_quests: [],
		quest_enrollment_blocked_until: null,
		quest_access_suspended_until: null,
	},
	'/safety-hub/@me': {
		classifications: [],
		guild_classifications: [],
		account_standing: { state: 100 },
		is_dsa_eligible: false,
		username: '',
		is_appeal_eligible: false,
		appeal_eligibility: [],
	},
	'/soundboard-default-sounds': [],
	'/sticker-packs': { sticker_packs: [] },
	'/store/published-listings/skus': [],
	'/store/published-listings/skus/:sku/subscription-plans': [],
	'/storefront/promotions': { promotions: [] },
	'/storefront/products/skus': { products: [] },
	'/storefront/pricing': {
		sku_price_map: {},
		pricing_result_id_map: {},
		reward_result_id_map: {},
		offer_result_id_map: {},
	},
	'/tutorial': { indicators_suppressed: true, indicators_confirmed: [] },
	'/user-profile-effects': { profile_effect_configs: [] },
	'/users/:user/application-identities': [],
	'/users/:user/badges': { badges: [] },
	'/users/@me/achievements/unread-state': {
		has_unread_new_achievement: false,
		has_unclaimed_achievements: false,
	},
	'/users/@me/activities/statistics/applications': [],
	'/users/@me/application-command-index': { applications: [], application_commands: [], version: '1' },
	'/users/@me/applications/:application/entitlements': [],
	'/users/@me/avatars': { avatars: [] },
	'/users/@me/billing/checkout-recovery': { is_eligible: false },
	'/users/@me/billing/country-code': { country_code: 'US' },
	'/users/@me/billing/history': [],
	'/users/@me/billing/location-info': { country_code: 'US', subdivision_code: 'CA' },
	'/users/@me/billing/nitro-affinity': [],
	'/users/@me/billing/payment-sources': [],
	'/users/@me/billing/payments': [],
	'/users/@me/billing/perks-relevance': { tiered_tenure_badge: {} },
	'/users/@me/billing/subscriptions': [],
	'/users/@me/collectibles-marketing': {},
	'/users/@me/collectibles-purchases': [],
	'/users/@me/connections': [],
	'/users/@me/consent': { personalization: { consented: false }, usage_statistics: { consented: false } },
	'/users/@me/email-settings': { initialized: true, categories: {} },
	'/users/@me/entitlements': [],
	'/users/@me/entitlements/gifts': [],
	'/users/@me/guilds/premium/subscription-slots': [],
	'/users/@me/guilds/premium/subscriptions': [],
	'/users/@me/guilds/premium/subscriptions/cooldown': { ends_at: null, limit: 0, remaining: 0 },
	'/users/@me/harvest': null,
	'/users/@me/library': [],
	'/users/@me/linked-users': { linked_users: [], users: [] },
	'/users/@me/mfa/webauthn/credentials': [],
	'/users/@me/notification-center/items': { limit: 25, items: [], cursor: null, has_more: false },
	'/users/@me/outbound-promotions/codes': [],
	'/users/@me/referrals/eligibility': {
		referrals_remaining: 0,
		sent_user_ids: [],
		refresh_at: null,
		has_eligible_friends: false,
		recipient_status: {},
		is_eligible_for_incentive: false,
		is_qualified_for_incentive: false,
		referral_incentive_status: 0,
	},
	'/users/@me/survey': { survey: null },
	'/users/@me/unclaimed-games': {},
	'/users/@me/virtual-currency/balance': { balance: 0 },
	'/widget-configs/developer': { applications: [], configs: {} },
	'/widget-configs/featured': { applications: [], configs: {} },
};

/**
 * registers stub routes for shop, quests, billing, telemetry, and other non-chat endpoints.
 *
 * @param router target API router
 */
export const extraRoutes = (router: Router): void => {
	for (const [path, body] of Object.entries(EMPTY)) {
		router.on('GET', path, () => new Reply(200, body));
	}

	router.on(
		'GET',
		'/collectibles-collection-sequenced-offers',
		() => new Reply(404, { message: '404: Not Found', code: 0 }),
	);
	for (const path of ['/quests/decision', '/quests/get-decisions']) {
		router.on('GET', path, () => ({
			request_id: 'mock',
			quest: null,
			creative: null,
			ad_identifiers: null,
			ad_context: null,
			response_ttl_seconds: 3600,
			metadata_sealed: '',
			traffic_metadata_sealed: '',
			provenance_metadata_sealed: null,
			...(path.endsWith('s') && { decisions: [] }),
		}));
	}
	router.on('POST', '/users/@me/billing/user-offer', () => ({
		user_trial_offer: null,
		user_discount_offer: null,
		user_discount: null,
	}));
	// which of several notices to show. without an answer, the client decides by itself
	router.on('POST', '/dismissible-content/arbitrate', () => ({}));
	router.on('GET', '/clips/autoclips/game-capabilities/:application', () => ({ capabilities: 0 }));
	router.on('GET', '/applications/:application/public', () => {
		throw unknown('User');
	});
	router.on('POST', '/guilds/:guild/migrate-command-scope', () => ({
		integration_ids_with_app_commands: [],
	}));
	router.on('GET', '/gateway', () => ({ url: 'wss://gateway.discord.gg' }));

	// reports about the client
	for (const path of ['/science', '/beaker', '/metrics', '/metrics/v2', '/track', '/users/@me/devices']) {
		router.on('POST', path, () => new Reply(204));
	}
};
