// oxlint-disable-next-line typescript/triple-slash-reference
/// <reference path="../.astro/types.d.ts" />
/// <reference types="bun" />
/// <reference types="vite/client" />

import type { ResolvedSession } from './server/auth/sessions'
import type { User } from './server/auth/users'

declare global {
	namespace App {
		interface Locals {
			/** Whether browsers reach the site over HTTPS. */
			secure: boolean
			session: ResolvedSession | null
			user: User | null
		}
	}
}
