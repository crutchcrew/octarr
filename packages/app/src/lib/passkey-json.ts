import * as v from 'valibot'

// The JSON the passkey endpoints and the pages' scripts send each other. Both ends parse with these,
// so neither takes the other's word for the shape.

/** How a browser can reach an authenticator. */
const Transport = v.picklist(['ble', 'cable', 'hybrid', 'internal', 'nfc', 'smart-card', 'usb'])

const names = v.pipe(v.array(v.string()), v.maxLength(16))

// A browser may name a transport that isn't known yet. It is dropped, not refused: a transport is
// only a hint for where to look for the authenticator.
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

// Everything an authenticator sends is base64url. The cap is far above a real answer, and keeps an
// absurd one away from the decoder.
const encoded = v.pipe(v.string(), v.maxLength(16_384))

// The extensions asked for change nothing on the server, so what they answered is left behind
const ignored = v.pipe(
	v.unknown(),
	v.transform(() => ({})),
)

const credential = {
	id: encoded,
	rawId: encoded,
	type: v.literal('public-key'),
	clientExtensionResults: v.optional(ignored, {}),
}

const attestation = v.object({
	clientDataJSON: encoded,
	attestationObject: encoded,
	transports: v.optional(transports, []),
})

const assertion = v.object({
	clientDataJSON: encoded,
	authenticatorData: encoded,
	signature: encoded,
	userHandle: v.optional(encoded),
})

/** What the account page posts once the browser has made a passkey. */
export const RegistrationBody = v.object({
	name: v.optional(v.string(), ''),
	response: v.object({ ...credential, response: attestation }),
})

/** What the sign-in page posts once a passkey has answered. */
export const AuthenticationBody = v.object({
	/** Where the visitor was headed, as the sign-in page's `next` parameter has it. */
	next: v.nullish(v.string(), null),
	response: v.object({ ...credential, response: assertion }),
})

/** Where the sign-in page goes after a passkey signed the visitor in. */
export const SignedIn = v.object({ location: v.string() })

/** The answer to a request that changed something and has nothing more to say. */
export const Done = v.object({})

/** The answer to a request that was turned down: a message to show as it is. */
export const Refused = v.object({ message: v.string() })
