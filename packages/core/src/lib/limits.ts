// Limits the forms state in their markup. The engine enforces them: its tests read this file and
// fail when the two drift apart.

/** The fewest characters a password may have. */
export const PASSWORD_MIN_LENGTH = 10

/** The most characters a passkey's name keeps. */
export const PASSKEY_NAME_MAX_LENGTH = 64
