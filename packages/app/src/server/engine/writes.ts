import type { Mode, PlaybookMode, Target } from './api/core-actions'

/** A change to the action kernel's switches. Admins only, signed in. */
export type ModeChange =
	| { op: 'set_mode'; mode: Mode }
	| { op: 'set_playbook_mode'; service: string; playbook: string | null; mode: PlaybookMode | null }
	| { op: 'engage_safe_mode'; reason: string }
	| { op: 'clear_safe_mode' }
	| { op: 'remove_rule'; id: string }

/** An answer to a decision, as a page sends it. */
export interface DecisionAnswer {
	choice: string
	/** An Always or Never rule to keep, for this playbook and this target. */
	remember: 'always' | 'never' | null
	/** The reader agreed to an action that deletes or replaces something. */
	confirmed: boolean
}

/** One action a page asks the kernel for: one playbook, aimed at one thing. */
export interface ProposalItem {
	playbook: string
	target: Target
	/** What it does, in a sentence, as the ledger shows it. */
	description: string
	/** What the playbook's handler needs to do it. */
	params: object
}

/** A mapping of a review's files to episodes, as its page sends it. */
export interface MappingSubmission {
	/** The files the page was drawn from, so a mapping of files that changed is not taken. */
	fingerprint: string
	/** The target chosen for each file, by the file's id; `skip` leaves it out. */
	mapping: Record<string, string>
}

/** An alias of a series, as the aliases page adds or removes it. */
export interface AliasAsk {
	app: string
	seriesId: number
	title: string
}

/** One control of a download client's panel, proposed to the kernel. */
export type ClientControl =
	| { control: 'speedLimits'; download: number | null; upload: number | null }
	| { control: 'altSpeeds'; on: boolean }
	| { control: 'activeLimit'; max: number }

/** What a page writes to the kernel or a service. */
export type Written =
	| ModeChange
	| DecisionAnswer
	| MappingSubmission
	| AliasAsk
	| ClientControl
	| { token: string }
	| { confirmed: boolean }
	| { service: string; items: ProposalItem[] }
	| Record<string, never>

/** A write, and the headers it goes with beside the engine's own. */
export interface Sending {
	body: Written
	headers?: Record<string, string>
}
