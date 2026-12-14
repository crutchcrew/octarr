// oxlint-disable-next-line typescript/triple-slash-reference
/// <reference path="../.astro/types.d.ts" />
/// <reference types="bun" />
/// <reference types="vite/client" />

import type { User } from './server/engine'

declare global {
	namespace App {
		interface Locals {
			/** Who the engine says is signed in. */
			user: User | null
			/** The event bus's version when the engine forwarded the request, as digits. */
			eventsVersion: string | null
		}
	}
}
