import type { IncidentSummary } from '@octarr/core/api/healer-incidents'
import type { IncidentRow } from '@octarr/core/api/healer-overview'

import { incidentHref, spoken } from './healer'
import { counted } from './outcomes'

/**
 * A cause in the words of someone who runs a media server, not of the catalogue. The engine's own
 * title stays the fallback, so a cause this list has not met yet still reads.
 */
const causes = new Map<string, string>([
	['F-C3', 'An app reports a health warning'],
	['F-C6', "An app doesn't answer"],
	['F-C9', 'An app refused its credentials'],
	['F-R2', 'Approved request is not in the library'],
	['F-R3', 'Request status is out of sync'],
	['F-R5', "The media server doesn't answer"],
	['F-R7', 'Season monitoring is off'],
	['F-S1', 'No search has run'],
	['F-S2', 'Only a season pack is available'],
	['F-S5', 'Still waiting for a search'],
	['F-S9', 'An indexer is unavailable'],
	['F-D1', 'No release matched the quality profile'],
	['F-D4', 'An existing download blocks new releases'],
	['F-Q1', 'Download stalled'],
	['F-Q2', 'Download has no metadata yet'],
	['F-Q3', 'Download has not started'],
	['F-Q4', 'Download failed'],
	['F-Q7', 'VPN disconnected'],
	['F-Q8', 'Download matches nothing in the library'],
	['F-Q9', 'Download is gone from the client'],
	['F-Q10', 'Low disk space'],
	['F-Q12', 'The download client denied access'],
	['F-I0', 'Download finished but was not imported'],
	['F-I1', 'Download holds unexpected files'],
	['F-I2', "Files couldn't be matched to episodes"],
	['F-I3', "Disc layout can't be imported"],
	['F-I4', 'Season pack is incomplete'],
	['F-I5', 'Download is already in the library'],
	['F-I6', 'Download matches no library title'],
	['F-I7', 'Manual import needed'],
	['F-I8', 'Some files are already in the library'],
	['F-I9', 'Archive needs extracting'],
	['F-I12', 'Import path or permissions problem'],
	['F-I16', 'Season pack is still downloading'],
	['F-I17', 'Downloaded file is damaged'],
	['F-L1', 'Library storage is unavailable'],
	['F-L2', 'File is missing from disk'],
	['F-L3', "The media server hasn't listed the file"],
	['F-L4', 'The media server matched the wrong title'],
	['F-L7', 'Subtitles are missing'],
	['F-L8', 'Unexpected default audio track'],
	['F-L10', 'File check is overdue'],
])

/** What a cause is called on a page. */
export function causeName(cause: string | null, fallback: string): string {
	return (cause === null ? undefined : causes.get(cause)) ?? fallback
}

/** The apps a `service <name>` scope can name, as a person calls them. */
const services = new Map<string, string>([
	['download_client', 'Download client'],
	['prowlarr', 'Prowlarr'],
	['sonarr', 'Sonarr'],
	['radarr', 'Radarr'],
	['seerr', 'Seerr'],
	['jellyfin', 'Jellyfin'],
	['bazarr', 'Bazarr'],
])

/**
 * What an incident is about. The engine hides a download's hash, so every download reads
 * "download [redacted]": the title of an item it affects tells them apart.
 */
export function subject(scope: string, example?: string | null): string {
	if (scope.startsWith('service ')) {
		const service = scope.slice('service '.length)

		return services.get(service) ?? spoken(service)
	}

	if (example !== undefined && example !== null && example !== '') {
		return example
	}

	if (scope.includes('[redacted]')) {
		return 'A download'
	}

	return spoken(scope)
}

/** What to do about each stage's problems when the cause has no advice of its own. */
const stageAdvice = new Map<string, string>([
	['search', 'Search for the item in Sonarr or Radarr and look at why each release was rejected.'],
	['download_client', "Open the download and look at its progress and the client's error."],
	['platform', "Check that app's address and key on the Apps page."],
	['requests', 'Compare the request in Seerr with the entry in Sonarr or Radarr.'],
	['import', 'Open the download and read what the app says about its files.'],
	['library', 'Check the file on disk, then rescan the library on the media server.'],
])

/** What to do about each cause that has one clear fix. */
const causeAdvice = new Map<string, string>([
	[
		'F-C6',
		'Open Apps and check the address and key of the app that does not answer. Nothing that depends on it can move until it does.',
	],
	['F-C9', 'The app turned the key down. Copy its current API key into the Apps page.'],
	[
		'F-Q12',
		'The download client turned octarr down. Check its user and password on the Apps page.',
	],
	['F-R5', 'Check that the media server is running and that its key on the Apps page still works.'],
	[
		'F-I0',
		'Open the download below and read what the app says. Most often the files need a manual import in Sonarr or Radarr.',
	],
	[
		'F-I2',
		"The app can't tell which episodes the files are. Use Manual Import in Sonarr and pick the episode for each file.",
	],
	['F-I7', 'Use Manual Import in Sonarr or Radarr and confirm the files.'],
	[
		'F-I5',
		'The library already has these files. Remove the download from the queue; you can keep its data to go on seeding.',
	],
	['F-I8', 'Import the files the library still lacks by hand, then remove the download.'],
	['F-I9', 'Extract the archive in the download folder, then run the import again.'],
	[
		'F-I12',
		'Check that the app can read the download folder: the path mapping and file permissions.',
	],
	['F-I17', 'Remove the download and its data, then search for another release.'],
	['F-R7', 'Turn monitoring on for the season in Sonarr if you want it downloaded.'],
	[
		'F-Q1',
		'The download has no seeds or made no progress. Remove it and search for another release.',
	],
	['F-Q4', 'Read the error in the download client, then remove the download and search again.'],
	['F-Q7', 'Reconnect the VPN. Downloads stay paused until it is back.'],
	[
		'F-Q9',
		"The client no longer has this download. Remove the leftover entry from the app's queue.",
	],
	['F-Q10', 'Free some space: the Space page lists downloads that can go.'],
	['F-L3', 'Check the library path on the media server and rescan the library.'],
	['F-L7', 'Check the subtitle languages in Bazarr and run a subtitle search.'],
	['F-L10', 'Play the file to see that it works, and check its audio and video tracks.'],
	['F-D1', 'Look at the rejected releases in Sonarr or Radarr, and at the quality profile.'],
])

/** What a person can do about a cause now, whatever octarr may do by itself. */
export function nextStep(cause: string, stage: string): string {
	return (
		causeAdvice.get(cause) ??
		stageAdvice.get(stage) ??
		'Open the affected items to see what each one waits for.'
	)
}

/** Whether an incident wants a person before anything else on the page. */
export function urgent(incident: { state: string; priority: string }): boolean {
	return (
		incident.priority === 'immediate' ||
		incident.state === 'needs_decision' ||
		incident.state === 'escalated'
	)
}

/** Every incident of one cause, as one line of the overview. */
export interface IncidentGroup {
	cause: string
	title: string
	/** The incident itself when the cause has one, otherwise the list filtered to the cause. */
	href: string
	/** How many incidents share the cause. */
	count: number
	/** Library items they hold up, together. */
	items: number
	urgent: boolean
	/** When the oldest of them began. */
	since: number
}

/**
 * The incidents by cause, the ones that want a person first, then by how much they hold up. Ten
 * downloads stuck for one reason are one thing to fix, not ten.
 */
export function incidentGroups(incidents: readonly IncidentRow[]): IncidentGroup[] {
	const groups = new Map<string, IncidentGroup>()

	for (const incident of incidents) {
		const group = groups.get(incident.cause)

		if (group === undefined) {
			groups.set(incident.cause, {
				cause: incident.cause,
				title: causeName(incident.cause, incident.causeTitle),
				href: incidentHref(incident.id),
				count: 1,
				items: incident.items,
				urgent: urgent(incident),
				since: incident.since,
			})
		} else {
			// More than one incident of a cause leads to the list of them, not to the first
			group.href = `/healer/incidents?${new URLSearchParams({ cause: incident.cause })}`
			group.count += 1
			group.items += incident.items
			group.urgent ||= urgent(incident)
			group.since = Math.min(group.since, incident.since)
		}
	}

	return [...groups.values()].toSorted(
		(a, b) => Number(b.urgent) - Number(a.urgent) || b.items - a.items || b.count - a.count,
	)
}

/** What an incident holds up, in a few words. */
export function affects(incident: Pick<IncidentSummary, 'items' | 'scope' | 'example'>): string {
	const about = subject(incident.scope, incident.example)

	return incident.items > 0 ? `${about} · ${counted(incident.items, 'item')}` : about
}
