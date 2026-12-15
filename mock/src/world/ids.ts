// Discord's IDs, which sort by when they were made

const EPOCH = 1420070400000n;
let increment = 0n;

/**
 * generates a new snowflake for the current millisecond.
 *
 * @returns numeric snowflake string
 */
export const newId = (): string => String(((BigInt(Date.now()) - EPOCH) << 22n) | (increment++ & 0xfffn));

/**
 * builds the smallest snowflake at `time`.
 *
 * @param time timestamp
 * @returns numeric snowflake string
 */
export const idAt = (time: Date): string => String((BigInt(time.getTime()) - EPOCH) << 22n);

/**
 * checks whether snowflake `a` is strictly older than `b`.
 *
 * @param a first snowflake
 * @param b second snowflake
 * @returns whether `a < b`
 */
export const isOlder = (a: string, b: string): boolean => BigInt(a) < BigInt(b);

/**
 * comparator ordering snowflakes from oldest to newest.
 *
 * @param a first snowflake
 * @param b second snowflake
 * @returns -1, 0, or 1
 */
export const byAge = (a: string, b: string): number => (a === b ? 0 : isOlder(a, b) ? -1 : 1);

/**
 * formats a timestamp in Discord's ISO-8601 microsecond format.
 *
 * @param time date to format (defaults to now)
 * @returns formatted timestamp string
 */
export const timestamp = (time: Date = new Date()): string => time.toISOString().replace('Z', '000+00:00');
