// what Discord's scanner says about attachments

/** the scanner's version. clients ask for media with an older one, or none, to be scanned */
export const SCAN_VERSION = 2;

/** Discord attachment flag bitmasks */
export const AttachmentFlag = {
	SPOILER: 1 << 3,
	/** blurred until clicked, or blocked, as the viewer's settings say */
	EXPLICIT: 1 << 4,
	GORE: 1 << 6,
	SELF_HARM: 1 << 7,
} as const;
