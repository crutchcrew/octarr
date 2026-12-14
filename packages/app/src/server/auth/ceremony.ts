/** What goes to the browser to start a passkey prompt, and the id of the challenge inside for its cookie. */
export interface Ceremony<Options> {
	challengeId: string
	options: Options
}

/** Why an answer was turned down, for the server's log. The browser is never told this much. */
export interface Refusal {
	ok: false
	reason: string
}

export function refusal(reason: string): Refusal {
	return { ok: false, reason }
}

/** The library throws an error for an answer it can't accept, with the reason as its message. This is for a throw that isn't one. */
export const UNCHECKED = 'the answer could not be checked'

export const NO_CHALLENGE = 'the challenge is unknown, expired or already used'
