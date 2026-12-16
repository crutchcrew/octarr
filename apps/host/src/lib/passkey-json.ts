import * as v from 'valibot'

// The JSON the engine's passkey endpoints answer the pages' scripts with. The scripts parse it with
// these, so they don't take the shape on trust. What the scripts post, the engine parses in turn
// (`engine/crates/octarr-core/src/auth/webauthn.rs`).

/** How a browser can reach an authenticator. */
const Transport = v.picklist(['ble', 'cable', 'hybrid', 'internal', 'nfc', 'smart-card', 'usb'])

const names = v.pipe(v.array(v.string()), v.maxLength(16))

// A transport that isn't known here is dropped, not refused: it is only a hint for where to look
// for the authenticator.
const transports = v.pipe(
	names,
	v.transform((sent) => sent.filter((name) => v.is(Transport, name))),
)

const requirement = v.picklist(['discouraged', 'preferred', 'required'])

const descriptor = v.object({
	id: v.string(),
	type: v.literal('public-key'),
	transports: v.optional(transports),
})

const algorithm = v.object({ alg: v.number(), type: v.literal('public-key') })

const selection = v.object({
	residentKey: requirement,
	requireResidentKey: v.boolean(),
	userVerification: requirement,
})

/** What the browser needs to make a passkey: the answer of `/api/passkeys/registration/options`. */
export const CreationOptions = v.object({
	rp: v.object({ id: v.string(), name: v.string() }),
	user: v.object({ id: v.string(), name: v.string(), displayName: v.string() }),
	challenge: v.string(),
	pubKeyCredParams: v.array(algorithm),
	timeout: v.number(),
	attestation: v.picklist(['direct', 'enterprise', 'indirect', 'none']),
	excludeCredentials: v.array(descriptor),
	authenticatorSelection: selection,
	extensions: v.object({ credProps: v.boolean() }),
})

/** What the browser needs to ask for a passkey: the answer of `/api/passkeys/authentication/options`. */
export const RequestOptions = v.object({
	challenge: v.string(),
	rpId: v.string(),
	timeout: v.number(),
	userVerification: requirement,
})

/** Where the sign-in page goes after a passkey signed the visitor in. */
export const SignedIn = v.object({ location: v.string() })

/** The answer to a request that changed something and has nothing more to say. */
export const Done = v.object({})

/** The answer to a request that was turned down: a message to show as it is. */
export const Refused = v.object({ message: v.string() })
