import { CryptoHasher } from 'bun'

/**
 * Secrets a page shows once, after the redirect that follows the form that made them. The form's
 * answer is a redirect, so reloading the page asks for it again and never makes a second secret.
 * The page takes the secret out as it shows it, so a reload, the history or another tab finds
 * nothing.
 *
 * A secret is kept in this process's memory only, for a few minutes, and only the session that
 * made it can take it. A restart in between loses it: the page then says it can't be shown, and
 * the reader makes another.
 */
export interface RevealStore {
	/** Keeps `secret` for `owner` and returns the key that takes it out. */
	put: (owner: string, secret: string) => string
	/** The secret under `key`, once, when `owner` put it there and it is still kept. */
	take: (owner: string, key: string) => string | undefined
}

interface Kept {
	owner: string
	secret: string
	until: number
}

/** How long a secret waits for its page. The redirect follows at once; this is for a slow one. */
const KEPT_FOR = 5 * 60 * 1000

/** How many secrets may wait at once. The oldest goes first when one more comes. */
const MOST_KEPT = 100

export interface RevealOptions {
	now?: () => number
	keptFor?: number
	mostKept?: number
}

/** 122 random bits, which a URL carries as they are. */
function newKey(): string {
	return crypto.randomUUID()
}

export function createRevealStore({
	now = Date.now,
	keptFor = KEPT_FOR,
	mostKept = MOST_KEPT,
}: RevealOptions = {}): RevealStore {
	// A map keeps the order things were put in, so the first key is the oldest
	const kept = new Map<string, Kept>()

	function prune(at: number): void {
		for (const [key, entry] of kept) {
			if (entry.until <= at) {
				kept.delete(key)
			}
		}
	}

	return {
		put: (owner, secret) => {
			const at = now()

			prune(at)

			while (kept.size >= mostKept) {
				const oldest = kept.keys().next()

				if (oldest.done === true) {
					break
				}

				kept.delete(oldest.value)
			}

			const key = newKey()

			kept.set(key, { owner, secret, until: at + keptFor })

			return key
		},
		take: (owner, key) => {
			const entry = kept.get(key)

			let secret: string | undefined

			// Another session's key takes nothing, and leaves the secret for its owner
			if (entry?.owner === owner) {
				kept.delete(key)
				secret = entry.until > now() ? entry.secret : undefined
			}

			return secret
		},
	}
}

/**
 * Who may take a secret out: the user and the session they made it in, as a digest, so the
 * store never holds the session's cookie.
 */
export function revealOwner(userId: string, session: string | undefined): string {
	return new CryptoHasher('sha256').update(`${userId}\n${session ?? ''}`).digest('hex')
}

let store: RevealStore | undefined

/** The store of this process. */
export function reveals(): RevealStore {
	store ??= createRevealStore()

	return store
}
