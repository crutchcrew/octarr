/**
 * The most a request body may hold. Every body here is a small form or a passkey's answer. The
 * adapter's own limit is 1 GiB, which one request from anyone could use to fill the server's memory.
 *
 * The engine refuses a larger body before it gets here (`MAX_BODY_BYTES` in
 * `engine/crates/octarr-core/src/proxy.rs`), and one of its tests reads this file: keep the value
 * a plain product of numbers, and change both together.
 */
export const MAX_BODY_BYTES = 256 * 1024
