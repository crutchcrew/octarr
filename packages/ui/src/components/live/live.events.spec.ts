import { describe, expect, it } from 'bun:test'

import { EventParser, type StreamEvent } from './live.events'

/* Feeds the chunks to a parser and hands back the events it made of them. */
function read(...chunks: string[]): StreamEvent[] {
	const events: StreamEvent[] = []

	const parser = new EventParser((event) => {
		events.push(event)
	})

	for (const chunk of chunks) {
		parser.feed(chunk)
	}

	return events
}

describe('event stream parser', () => {
	it('reads an event with its name and its data', () => {
		const events = read('event: change\ndata: {"topics":["downloads"]}\n\n')

		expect(events).toEqual([{ name: 'change', data: '{"topics":["downloads"]}' }])
	})

	it('calls an event without a name a message', () => {
		const events = read('data: hello\n\n')

		expect(events).toEqual([{ name: 'message', data: 'hello' }])
	})

	it.each([
		['LF', 'event: change\ndata: one\n\n'],
		['CR LF', 'event: change\r\ndata: one\r\n\r\n'],
		['CR', 'event: change\rdata: one\r\r'],
	])('reads lines that end with %s', (_what, text) => {
		const events = read(text)

		expect(events).toEqual([{ name: 'change', data: 'one' }])
	})

	it('reads a chunk that ends inside a line together with the next', () => {
		const events = read('eve', 'nt: cha', 'nge\nda', 'ta: one\n', '\n')

		expect(events).toEqual([{ name: 'change', data: 'one' }])
	})

	it('reads a CR LF that the network cut in two as one line end', () => {
		const events = read('event: change\r', '\ndata: one\r', '\n\r', '\ndata: two\r\n\r\n')

		expect(events).toEqual([
			{ name: 'change', data: 'one' },
			{ name: 'message', data: 'two' },
		])
	})

	it('joins several data lines with line breaks', () => {
		const events = read('data: one\ndata: two\ndata:\ndata: four\n\n')

		expect(events).toEqual([{ name: 'message', data: 'one\ntwo\n\nfour' }])
	})

	it('reads past comments, which are the heartbeat, and past fields it does not know', () => {
		const events = read(': ping\n\n: ping\nid: 7\nretry: 100\nevent: change\ndata: one\n\n')

		expect(events).toEqual([{ name: 'change', data: 'one' }])
	})

	it('takes one space after the colon off, and no more', () => {
		const events = read('data:one\n\ndata:  two\n\ndata\n\n')

		expect(events).toEqual([
			{ name: 'message', data: 'one' },
			{ name: 'message', data: ' two' },
			{ name: 'message', data: '' },
		])
	})

	it('makes no event of a name without data, and forgets the name', () => {
		const events = read('event: change\n\ndata: one\n\n')

		expect(events).toEqual([{ name: 'message', data: 'one' }])
	})

	it('holds an event back until its blank line came', () => {
		const events = read('event: change\ndata: one\n')

		expect(events).toEqual([])
	})
})
