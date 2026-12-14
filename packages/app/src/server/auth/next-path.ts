// Any origin works: it only lets the URL parser resolve a path
const ORIGIN = 'http://octarr.invalid'

/**
 * The path to return to after signing in, from the `next` query parameter. Anything that could leave
 * the site (another origin, a scheme-relative path, control characters) becomes the home page.
 */
export function safeNextPath(value: string | null): string {
	if (value === null || !value.startsWith('/')) {
		return '/'
	}

	for (const char of value) {
		const code = char.codePointAt(0) ?? 0

		if (char === '\\' || code < 0x20 || code === 0x7f) {
			return '/'
		}
	}

	if (!URL.canParse(value, ORIGIN)) {
		return '/'
	}

	const url = new URL(value, ORIGIN)

	// Dot segments can leave a scheme-relative path behind: `/.//evil.example` becomes `//evil.example`
	if (url.origin !== ORIGIN || url.pathname.startsWith('//')) {
		return '/'
	}

	return url.pathname + url.search
}

/** The sign-in page address that returns to `url` afterwards. */
export function signInPath(url: URL): string {
	const next = url.pathname + url.search

	return next === '/' ? '/login' : `/login?next=${encodeURIComponent(next)}`
}
