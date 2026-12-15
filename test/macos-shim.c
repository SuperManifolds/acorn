// test-only macOS sandbox shim: isolates DNS, loopback port 443, TLS CA trust, and Keychain
#include <arpa/inet.h>
#include <CoreFoundation/CoreFoundation.h>
#include <errno.h>
#include <netdb.h>
#include <netinet/in.h>
#include <objc/message.h>
#include <objc/runtime.h>
#include <pthread.h>
#include <Security/Security.h>
#include <spawn.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>

#define DYLD_INTERPOSE(_replacement, _replacee) \
	__attribute__((used)) static struct { const void *replacement; const void *replacee; } \
	_interpose_##_replacee __attribute__((section("__DATA,__interpose"))) = { \
		(const void *)(uintptr_t)&_replacement, \
		(const void *)(uintptr_t)&_replacee \
	};

// remove this shim from DYLD_INSERT_LIBRARIES once the final process image runs so arm64e child processes aren't killed
__attribute__((constructor))
static void strip_self_from_dyld_insert(void) {
	const char *env = getenv("DYLD_INSERT_LIBRARIES");
	if (!env || !*env) return;
	size_t len = strlen(env);
	char *out = malloc(len + 1);
	if (!out) return;
	out[0] = '\0';
	const char *p = env;
	while (*p) {
		const char *colon = strchr(p, ':');
		size_t part_len = colon ? (size_t)(colon - p) : strlen(p);
		const char *slash = NULL;
		for (size_t i = 0; i < part_len; i++) {
			if (p[i] == '/') slash = p + i;
		}
		const char *base = slash ? slash + 1 : p;
		size_t base_len = (size_t)((p + part_len) - base);
		if (part_len > 0 && !(base_len == strlen("sandbox-shim.dylib") && memcmp(base, "sandbox-shim.dylib", base_len) == 0)) {
			if (out[0]) strcat(out, ":");
			strncat(out, p, part_len);
		}
		p = colon ? colon + 1 : p + part_len;
	}
	if (out[0]) setenv("DYLD_INSERT_LIBRARIES", out, 1);
	else unsetenv("DYLD_INSERT_LIBRARIES");
	free(out);
}

// sandbox UI hooks: always suppress macOS notifications/badges/attention requests; in headless mode also
// keep Phoenix out of the Dock and menu bar, unfocused, and invisible while still driving GPUI frames
static IMP orig_set_activation_policy = NULL;
static IMP orig_status_item_with_length = NULL;

static BOOL headless_set_activation_policy(id self, SEL _cmd, long policy) {
	(void)policy;
	// NSApplicationActivationPolicyProhibited (2): no Dock icon, no menu bar, cannot steal focus
	return ((BOOL (*)(id, SEL, long))orig_set_activation_policy)(self, _cmd, 2);
}

static void noop_0(id self, SEL _cmd) {
	(void)self;
	(void)_cmd;
}

static void noop_bool(id self, SEL _cmd, BOOL flag) {
	(void)self;
	(void)_cmd;
	(void)flag;
}

static void noop_id(id self, SEL _cmd, id arg) {
	(void)self;
	(void)_cmd;
	(void)arg;
}

static long noop_request_user_attention(id self, SEL _cmd, unsigned long request_type) {
	(void)self;
	(void)_cmd;
	(void)request_type;
	return 0;
}

static void block_add_notification_request(id self, SEL _cmd, id request, void (^completion)(id)) {
	(void)self;
	(void)_cmd;
	(void)request;
	fprintf(stderr, "[sandbox-shim] suppressed macOS notification\n");
	if (completion) completion(nil);
}

static void block_request_notification_auth(id self, SEL _cmd, unsigned long opts, void (^completion)(BOOL, id)) {
	(void)self;
	(void)_cmd;
	(void)opts;
	if (completion) completion(NO, nil);
}

static void block_get_notifications_empty(id self, SEL _cmd, void (^completion)(id)) {
	(void)self;
	(void)_cmd;
	if (!completion) return;
	Class ns_array = objc_getClass("NSArray");
	id empty = ns_array ? ((id (*)(id, SEL))objc_msgSend)((id)ns_array, sel_registerName("array")) : nil;
	completion(empty);
}

static id headless_status_item_with_length(id self, SEL _cmd, double length) {
	id item = ((id (*)(id, SEL, double))orig_status_item_with_length)(self, _cmd, length);
	if (item) {
		((void (*)(id, SEL, BOOL))objc_msgSend)(item, sel_registerName("setVisible:"), NO);
	}
	return item;
}

static void headless_hide_window(id self, SEL _cmd, id sender) {
	(void)_cmd;
	(void)sender;
	((void (*)(id, SEL, double))objc_msgSend)(self, sel_registerName("setAlphaValue:"), 0.0);
	((void (*)(id, SEL, BOOL))objc_msgSend)(self, sel_registerName("setHasShadow:"), NO);
	((void (*)(id, SEL, BOOL))objc_msgSend)(self, sel_registerName("setIgnoresMouseEvents:"), YES);
	// orderBack keeps the window unfocused and invisible while letting CVDisplayLink/GPUI render frames
	((void (*)(id, SEL, id))objc_msgSend)(self, sel_registerName("orderBack:"), nil);
}

static void headless_hide_window_0(id self, SEL _cmd) {
	headless_hide_window(self, _cmd, nil);
}

static unsigned long headless_occlusion_state(id self, SEL _cmd) {
	(void)self;
	(void)_cmd;
	// NSWindowOcclusionStateVisible (1 << 1) keeps GPUI drawing frames invisibly even behind other windows
	return 1UL << 1;
}

static IMP replace_method(Class cls, const char *name, IMP imp) {
	if (!cls) return NULL;
	Method m = class_getInstanceMethod(cls, sel_registerName(name));
	return m ? method_setImplementation(m, imp) : NULL;
}

__attribute__((constructor))
static void install_ui_hooks(void) {
	// always prevent sandboxed runs from posting/clearing macOS notifications, badging the Dock, or bouncing
	Class unc = objc_getClass("UNUserNotificationCenter");
	replace_method(unc, "addNotificationRequest:withCompletionHandler:", (IMP)block_add_notification_request);
	replace_method(unc, "requestAuthorizationWithOptions:completionHandler:", (IMP)block_request_notification_auth);
	replace_method(unc, "setNotificationCategories:", (IMP)noop_id);
	replace_method(unc, "removeDeliveredNotificationsWithIdentifiers:", (IMP)noop_id);
	replace_method(unc, "removePendingNotificationRequestsWithIdentifiers:", (IMP)noop_id);
	replace_method(unc, "removeAllDeliveredNotifications", (IMP)noop_0);
	replace_method(unc, "removeAllPendingNotificationRequests", (IMP)noop_0);
	replace_method(unc, "getDeliveredNotificationsWithCompletionHandler:", (IMP)block_get_notifications_empty);
	replace_method(unc, "getPendingNotificationRequestsWithCompletionHandler:", (IMP)block_get_notifications_empty);

	Class legacy_unc = objc_getClass("NSUserNotificationCenter");
	replace_method(legacy_unc, "deliverNotification:", (IMP)noop_id);
	replace_method(legacy_unc, "scheduleNotification:", (IMP)noop_id);
	replace_method(legacy_unc, "removeAllDeliveredNotifications", (IMP)noop_0);

	replace_method(objc_getClass("NSDockTile"), "setBadgeLabel:", (IMP)noop_id);

	Class app = objc_getClass("NSApplication");
	replace_method(app, "requestUserAttention:", (IMP)noop_request_user_attention);

	const char *headless = getenv("ACORN_SANDBOX_HEADLESS");
	if (!headless || strcmp(headless, "1") != 0) return;

	orig_set_activation_policy = replace_method(app, "setActivationPolicy:", (IMP)headless_set_activation_policy);
	replace_method(app, "activateIgnoringOtherApps:", (IMP)noop_bool);
	replace_method(app, "activate", (IMP)noop_0);

	Class status_bar = objc_getClass("NSStatusBar");
	orig_status_item_with_length = replace_method(status_bar, "statusItemWithLength:", (IMP)headless_status_item_with_length);

	Class win = objc_getClass("NSWindow");
	replace_method(win, "makeKeyAndOrderFront:", (IMP)headless_hide_window);
	replace_method(win, "orderFront:", (IMP)headless_hide_window);
	replace_method(win, "orderFrontRegardless", (IMP)headless_hide_window_0);
	replace_method(win, "occlusionState", (IMP)headless_occlusion_state);
}

static bool is_mock_host(const char *host) {
	if (!host) return false;
	const char *list = getenv("ACORN_SANDBOX_HOSTS");
	if (!list) return false;
	size_t hlen = strlen(host);
	const char *p = list;
	while (*p) {
		while (*p == ' ' || *p == '\t') p++;
		const char *start = p;
		while (*p && *p != ' ' && *p != '\t') p++;
		size_t len = (size_t)(p - start);
		if (len == hlen && strncasecmp(start, host, len) == 0) return true;
	}
	return false;
}

static bool is_loopback_name(const char *host) {
	return !host || strcmp(host, "localhost") == 0 || strcmp(host, "127.0.0.1") == 0 || strcmp(host, "::1") == 0;
}

static int my_getaddrinfo(
	const char *hostname,
	const char *servname,
	const struct addrinfo *hints,
	struct addrinfo **res
) {
	if (is_mock_host(hostname)) {
		return getaddrinfo("127.0.0.1", servname, hints, res);
	}
	if (is_loopback_name(hostname)) {
		return getaddrinfo(hostname, servname, hints, res);
	}
	return EAI_NONAME;
}
DYLD_INTERPOSE(my_getaddrinfo, getaddrinfo)

static int sandbox_tls_port(void) {
	const char *s = getenv("ACORN_SANDBOX_TLS_PORT");
	return s ? atoi(s) : 0;
}

static int my_connect(int sockfd, const struct sockaddr *addr, socklen_t addrlen) {
	if (!addr) return connect(sockfd, addr, addrlen);
	int tls_port = sandbox_tls_port();
	if (addr->sa_family == AF_INET && addrlen >= sizeof(struct sockaddr_in)) {
		struct sockaddr_in copy;
		memcpy(&copy, addr, sizeof(copy));
		uint32_t ip = ntohl(copy.sin_addr.s_addr);
		if ((ip >> 24) != 127) {
			errno = EHOSTUNREACH;
			return -1;
		}
		if (tls_port > 0 && ntohs(copy.sin_port) == 443) {
			copy.sin_port = htons((uint16_t)tls_port);
			return connect(sockfd, (const struct sockaddr *)&copy, sizeof(copy));
		}
	} else if (addr->sa_family == AF_INET6 && addrlen >= sizeof(struct sockaddr_in6)) {
		struct sockaddr_in6 copy;
		memcpy(&copy, addr, sizeof(copy));
		if (!IN6_IS_ADDR_LOOPBACK(&copy.sin6_addr)) {
			errno = EHOSTUNREACH;
			return -1;
		}
		if (tls_port > 0 && ntohs(copy.sin6_port) == 443) {
			copy.sin6_port = htons((uint16_t)tls_port);
			return connect(sockfd, (const struct sockaddr *)&copy, sizeof(copy));
		}
	}
	return connect(sockfd, addr, addrlen);
}
DYLD_INTERPOSE(my_connect, connect)

static bool block_headless_spawn(const char *path) {
	if (!path) return false;
	const char *headless = getenv("ACORN_SANDBOX_HEADLESS");
	if (!headless || strcmp(headless, "1") != 0) return false;
	const char *slash = strrchr(path, '/');
	const char *base = slash ? slash + 1 : path;
	if (strcmp(base, "osascript") == 0) {
		fprintf(stderr, "[sandbox-shim] suppressed headless osascript spawn\n");
		return true;
	}
	return false;
}

static int my_posix_spawn(
	pid_t *pid,
	const char *path,
	const posix_spawn_file_actions_t *file_actions,
	const posix_spawnattr_t *attrp,
	char *const argv[],
	char *const envp[]
) {
	if (block_headless_spawn(path)) return EACCES;
	return posix_spawn(pid, path, file_actions, attrp, argv, envp);
}
DYLD_INTERPOSE(my_posix_spawn, posix_spawn)

static int my_posix_spawnp(
	pid_t *pid,
	const char *file,
	const posix_spawn_file_actions_t *file_actions,
	const posix_spawnattr_t *attrp,
	char *const argv[],
	char *const envp[]
) {
	if (block_headless_spawn(file)) return EACCES;
	return posix_spawnp(pid, file, file_actions, attrp, argv, envp);
}
DYLD_INTERPOSE(my_posix_spawnp, posix_spawnp)

static CFArrayRef load_ca_der(const char *path) {
	if (!path) return NULL;
	FILE *f = fopen(path, "rb");
	if (!f) return NULL;
	CFArrayRef result = NULL;
	unsigned char *buf = NULL;
	CFDataRef der = NULL;
	SecCertificateRef cert = NULL;

	if (fseek(f, 0, SEEK_END) != 0) goto cleanup;
	long sz = ftell(f);
	if (sz <= 0 || sz >= 1024 * 1024 || fseek(f, 0, SEEK_SET) != 0) goto cleanup;
	buf = malloc((size_t)sz);
	if (!buf || fread(buf, 1, (size_t)sz, f) != (size_t)sz) goto cleanup;
	der = CFDataCreate(kCFAllocatorDefault, buf, sz);
	if (!der) goto cleanup;
	cert = SecCertificateCreateWithData(kCFAllocatorDefault, der);
	if (!cert) goto cleanup;
	const void *vals[] = { cert };
	result = CFArrayCreate(kCFAllocatorDefault, vals, 1, &kCFTypeArrayCallBacks);

cleanup:
	if (cert) CFRelease(cert);
	if (der) CFRelease(der);
	free(buf);
	fclose(f);
	return result;
}

static CFArrayRef load_sandbox_anchors(void) {
	static CFArrayRef cached = NULL;
	static bool loaded = false;
	static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
	pthread_mutex_lock(&mu);
	if (!loaded) {
		loaded = true;
		cached = load_ca_der(getenv("ACORN_SANDBOX_CA_DER"));
	}
	pthread_mutex_unlock(&mu);
	return cached;
}

static bool my_SecTrustEvaluateWithError(SecTrustRef trust, CFErrorRef *error) {
	CFArrayRef anchors = load_sandbox_anchors();
	if (anchors) {
		SecTrustSetAnchorCertificates(trust, anchors);
		SecTrustSetAnchorCertificatesOnly(trust, true);
	}
	return SecTrustEvaluateWithError(trust, error);
}
DYLD_INTERPOSE(my_SecTrustEvaluateWithError, SecTrustEvaluateWithError)

// in-memory sandbox keychain seeded from ACORN_SANDBOX_SECRETS (`account\tvalue\n` lines)
typedef struct Secret {
	char *account;
	unsigned char *data;
	size_t len;
	struct Secret *next;
} Secret;

static pthread_mutex_t kc_mu = PTHREAD_MUTEX_INITIALIZER;
static Secret *kc_head = NULL;
static bool kc_loaded = false;

static void kc_load_locked(void) {
	if (kc_loaded) return;
	kc_loaded = true;
	const char *path = getenv("ACORN_SANDBOX_SECRETS");
	if (!path) return;
	FILE *f = fopen(path, "r");
	if (!f) return;
	char line[8192];
	while (fgets(line, sizeof(line), f)) {
		size_t n = strlen(line);
		while (n > 0 && (line[n - 1] == '\n' || line[n - 1] == '\r')) line[--n] = '\0';
		char *tab = strchr(line, '\t');
		if (!tab) continue;
		*tab = '\0';
		Secret *s = calloc(1, sizeof(Secret));
		s->account = strdup(line);
		s->len = strlen(tab + 1);
		s->data = malloc(s->len);
		memcpy(s->data, tab + 1, s->len);
		s->next = kc_head;
		kc_head = s;
	}
	fclose(f);
}

static bool cfstring_to_cstr(CFTypeRef obj, char *buf, size_t cap) {
	if (!obj || CFGetTypeID(obj) != CFStringGetTypeID()) return false;
	return CFStringGetCString((CFStringRef)obj, buf, (CFIndex)cap, kCFStringEncodingUTF8);
}

static CFTypeRef secret_to_cf(const Secret *s, bool want_attrs, bool want_data) {
	if (!want_attrs) {
		return CFDataCreate(kCFAllocatorDefault, s->data, (CFIndex)s->len);
	}
	CFMutableDictionaryRef d = CFDictionaryCreateMutable(
		kCFAllocatorDefault, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks
	);
	CFStringRef a = CFStringCreateWithCString(kCFAllocatorDefault, s->account, kCFStringEncodingUTF8);
	CFDictionarySetValue(d, kSecAttrAccount, a);
	CFRelease(a);
	if (want_data) {
		CFDataRef v = CFDataCreate(kCFAllocatorDefault, s->data, (CFIndex)s->len);
		CFDictionarySetValue(d, kSecValueData, v);
		CFRelease(v);
	}
	return d;
}

static OSStatus my_SecItemCopyMatching(CFDictionaryRef query, CFTypeRef *result) {
	if (!getenv("ACORN_SANDBOX_SECRETS")) {
		return SecItemCopyMatching(query, result);
	}
	char acct[512] = {0};
	CFTypeRef acct_ref = query ? CFDictionaryGetValue(query, kSecAttrAccount) : NULL;
	bool has_acct = cfstring_to_cstr(acct_ref, acct, sizeof(acct));

	bool want_data = query && CFDictionaryGetValue(query, kSecReturnData) == kCFBooleanTrue;
	bool want_attrs = query && CFDictionaryGetValue(query, kSecReturnAttributes) == kCFBooleanTrue;
	CFTypeRef limit = query ? CFDictionaryGetValue(query, kSecMatchLimit) : NULL;
	bool match_all = limit && CFEqual(limit, kSecMatchLimitAll);

	pthread_mutex_lock(&kc_mu);
	kc_load_locked();

	if (match_all) {
		CFMutableArrayRef arr = CFArrayCreateMutable(kCFAllocatorDefault, 0, &kCFTypeArrayCallBacks);
		for (Secret *s = kc_head; s; s = s->next) {
			if (has_acct && strcmp(s->account, acct) != 0) continue;
			if (!want_attrs && !want_data) continue;
			CFTypeRef item = secret_to_cf(s, want_attrs, want_data);
			CFArrayAppendValue(arr, item);
			CFRelease(item);
		}
		pthread_mutex_unlock(&kc_mu);
		if (CFArrayGetCount(arr) == 0) {
			CFRelease(arr);
			return errSecItemNotFound;
		}
		if (result) *result = arr;
		else CFRelease(arr);
		return errSecSuccess;
	}

	Secret *found = NULL;
	for (Secret *s = kc_head; s; s = s->next) {
		if (!has_acct || strcmp(s->account, acct) == 0) {
			found = s;
			break;
		}
	}
	if (!found) {
		pthread_mutex_unlock(&kc_mu);
		return errSecItemNotFound;
	}
	if (result) {
		*result = secret_to_cf(found, want_attrs, want_data);
	}
	pthread_mutex_unlock(&kc_mu);
	return errSecSuccess;
}
DYLD_INTERPOSE(my_SecItemCopyMatching, SecItemCopyMatching)

static OSStatus my_SecItemAdd(CFDictionaryRef attributes, CFTypeRef *result) {
	if (!getenv("ACORN_SANDBOX_SECRETS")) {
		return SecItemAdd(attributes, result);
	}
	char acct[512] = {0};
	CFTypeRef acct_ref = attributes ? CFDictionaryGetValue(attributes, kSecAttrAccount) : NULL;
	CFTypeRef data_ref = attributes ? CFDictionaryGetValue(attributes, kSecValueData) : NULL;
	if (!cfstring_to_cstr(acct_ref, acct, sizeof(acct)) || !data_ref || CFGetTypeID(data_ref) != CFDataGetTypeID()) {
		return errSecSuccess;
	}
	CFDataRef data = (CFDataRef)data_ref;
	size_t len = (size_t)CFDataGetLength(data);
	pthread_mutex_lock(&kc_mu);
	kc_load_locked();
	for (Secret *s = kc_head; s; s = s->next) {
		if (strcmp(s->account, acct) == 0) {
			pthread_mutex_unlock(&kc_mu);
			return errSecDuplicateItem;
		}
	}
	Secret *s = calloc(1, sizeof(Secret));
	s->account = strdup(acct);
	s->len = len;
	s->data = malloc(len);
	memcpy(s->data, CFDataGetBytePtr(data), len);
	s->next = kc_head;
	kc_head = s;
	pthread_mutex_unlock(&kc_mu);
	if (result) *result = NULL;
	return errSecSuccess;
}
DYLD_INTERPOSE(my_SecItemAdd, SecItemAdd)

static OSStatus my_SecItemUpdate(CFDictionaryRef query, CFDictionaryRef attributesToUpdate) {
	if (!getenv("ACORN_SANDBOX_SECRETS")) {
		return SecItemUpdate(query, attributesToUpdate);
	}
	char acct[512] = {0};
	CFTypeRef acct_ref = query ? CFDictionaryGetValue(query, kSecAttrAccount) : NULL;
	CFTypeRef data_ref = attributesToUpdate ? CFDictionaryGetValue(attributesToUpdate, kSecValueData) : NULL;
	if (!cfstring_to_cstr(acct_ref, acct, sizeof(acct))) return errSecItemNotFound;
	pthread_mutex_lock(&kc_mu);
	kc_load_locked();
	for (Secret *s = kc_head; s; s = s->next) {
		if (strcmp(s->account, acct) == 0) {
			if (data_ref && CFGetTypeID(data_ref) == CFDataGetTypeID()) {
				CFDataRef data = (CFDataRef)data_ref;
				size_t len = (size_t)CFDataGetLength(data);
				free(s->data);
				s->data = malloc(len);
				memcpy(s->data, CFDataGetBytePtr(data), len);
				s->len = len;
			}
			pthread_mutex_unlock(&kc_mu);
			return errSecSuccess;
		}
	}
	pthread_mutex_unlock(&kc_mu);
	return errSecItemNotFound;
}
DYLD_INTERPOSE(my_SecItemUpdate, SecItemUpdate)

static OSStatus my_SecItemDelete(CFDictionaryRef query) {
	if (!getenv("ACORN_SANDBOX_SECRETS")) {
		return SecItemDelete(query);
	}
	char acct[512] = {0};
	CFTypeRef acct_ref = query ? CFDictionaryGetValue(query, kSecAttrAccount) : NULL;
	bool has_acct = cfstring_to_cstr(acct_ref, acct, sizeof(acct));
	pthread_mutex_lock(&kc_mu);
	kc_load_locked();
	Secret **cur = &kc_head;
	bool removed = false;
	while (*cur) {
		if (!has_acct || strcmp((*cur)->account, acct) == 0) {
			Secret *dead = *cur;
			*cur = dead->next;
			free(dead->account);
			free(dead->data);
			free(dead);
			removed = true;
			if (has_acct) break;
		} else {
			cur = &(*cur)->next;
		}
	}
	pthread_mutex_unlock(&kc_mu);
	return removed ? errSecSuccess : errSecItemNotFound;
}
DYLD_INTERPOSE(my_SecItemDelete, SecItemDelete)
