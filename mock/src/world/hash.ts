const rotate = (x: number, by: number) => (x << by) | (x >>> (32 - by));
const scramble = (k: number) => Math.imul(rotate(Math.imul(k, 0xcc9e2d51), 15), 0x1b873593);

/**
 * computes MurmurHash3 (32-bit, seed 0), used by Discord for experiment and member-list IDs.
 *
 * @param text UTF-8 input string
 * @returns unsigned 32-bit hash
 */
export const murmur3 = (text: string): number => {
	const data = Buffer.from(text);
	const whole = data.length & ~3;
	let hash = 0;
	for (let at = 0; at < whole; at += 4) {
		hash = (Math.imul(rotate(hash ^ scramble(data.readInt32LE(at)), 13), 5) + 0xe6546b64) | 0;
	}
	let tail = 0;
	for (let at = data.length - 1; at >= whole; at--) {
		tail = (tail << 8) | data[at];
	}
	hash ^= scramble(tail) ^ data.length;
	hash = Math.imul(hash ^ (hash >>> 16), 0x85ebca6b);
	hash = Math.imul(hash ^ (hash >>> 13), 0xc2b2ae35);
	return (hash ^ (hash >>> 16)) >>> 0;
};
