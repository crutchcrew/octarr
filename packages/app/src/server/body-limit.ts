/**
 * The most a request body may hold. Every body here is a small form or a passkey's answer. The
 * adapter's own limit is 1 GiB, which one request from anyone could use to fill the server's memory.
 */
export const MAX_BODY_BYTES = 256 * 1024
