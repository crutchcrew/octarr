import { describe, expect, it } from 'bun:test'

import type { ActiveTransfer } from '@octarr/core/api/downloads-active'
import type { ContentDownload } from '@octarr/core/api/healer-content'

import { flowOf, flowWords, liveTransfers, ringOf } from './flow'

function download(more: Partial<ContentDownload> = {}): ContentDownload {
	return {
		reference: 't1',
		client: 'torrents',
		release: 'A.Release',
		state: 'downloading',
		progress: 250,
		size: 1000,
		sizeLeft: 750,
		seeds: 4,
		cause: null,
		problem: null,
		messages: [],
		...more,
	}
}

function transfer(more: Partial<ActiveTransfer> = {}): ActiveTransfer {
	return {
		reference: 't1',
		client: 'torrents',
		state: 'downloading',
		progress: 0.5,
		size: 1000,
		downloaded: 500,
		downloadSpeed: 2_000_000,
		uploadSpeed: 0,
		etaSeconds: 90,
		seeds: 9,
		peers: 1,
		...more,
	}
}

function live(...transfers: ActiveTransfer[]) {
	return liveTransfers({
		transfers,
		downloadSpeed: 0,
		uploadSpeed: 0,
		silent: [],
		polledAt: 1,
	})
}

describe('flow', () => {
	it('shows what the client says now over what the last pass saw', () => {
		const flow = flowOf([download()], live(transfer()))

		expect(flow).toEqual({ progress: 0.5, speed: 2_000_000, eta: 90, seeds: 9 })
		expect(flow === null ? [] : flowWords(flow)).toEqual(['50%', '2.0 MB/s', '1 min 30 s left'])
	})

	it('shows how far the last pass saw a download when no client tells', () => {
		const flow = flowOf([download()], live())

		expect(flow).toEqual({ progress: 0.25, speed: null, eta: null, seeds: 4 })
		expect(flow === null ? [] : flowWords(flow)).toEqual(['25%'])
	})

	it('weighs several downloads by size and adds up their speeds', () => {
		const flow = flowOf(
			[download(), download({ reference: 't2' })],
			live(transfer(), transfer({ reference: 't2', size: 3000, progress: 0.9, etaSeconds: 200 })),
		)

		expect(flow?.progress).toBeCloseTo(0.8)
		expect(flow?.speed).toBe(4_000_000)
		expect(flow?.eta).toBe(200)
		expect(flow?.seeds).toBeNull()
	})

	it('promises no time while one of the downloads can’t tell its own', () => {
		const flow = flowOf(
			[download(), download({ reference: 't2' })],
			live(transfer(), transfer({ reference: 't2', etaSeconds: null })),
		)

		expect(flow?.eta).toBeNull()
		expect(flowOf([], live())).toBeNull()
	})

	it('names no time left for a transfer that stands still', () => {
		const still = transfer({ downloadSpeed: 0, etaSeconds: 90 })

		const both = flowOf(
			[download(), download({ reference: 't2' })],
			live(still, transfer({ reference: 't2' })),
		)

		expect(both?.eta).toBeNull()

		const flow = flowOf([download()], live(still))

		expect(flow?.speed).toBe(0)
		expect(flow?.eta).toBeNull()
	})

	it('promises no time while a download’s client is silent', () => {
		const flow = flowOf([download(), download({ reference: 't2' })], live(transfer()))

		expect(flow?.eta).toBeNull()
	})

	it('is not done while a download still waits for its metadata', () => {
		const flow = flowOf(
			[
				download({ reference: null, progress: 1000 }),
				download({ reference: null, size: 0, progress: 0 }),
			],
			live(),
		)

		expect(flow?.progress).toBe(0.5)
	})

	it('counts a download with no size yet', () => {
		const flow = flowOf([download({ reference: null, size: 0, progress: 0 })], live())

		expect(flow?.progress).toBe(0)
	})

	it('rings only what is coming in, or stopped halfway', () => {
		const half = flowOf([download({ reference: null, progress: 500 })], live())

		const done = flowOf([download({ reference: null, progress: 1000 })], live())

		expect(ringOf('downloading', half)).toBe(0.5)
		expect(ringOf('stalled', half)).toBe(0.5)
		expect(ringOf('failed', half)).toBeUndefined()
		expect(ringOf('downloading', done)).toBeUndefined()
		expect(ringOf('downloading', null)).toBeUndefined()
	})
})
