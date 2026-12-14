/** One event off the stream: its name, `message` where the stream gives none, and its data. */
export interface StreamEvent {
	name: string
	data: string
}

/**
 * Reads the event-stream format (`text/event-stream`) a chunk at a time, the way the browser's
 * `EventSource` does. A chunk ends wherever the network cut it: inside a line, or between the two
 * characters of a line end. Lines end with LF, CR or CR LF. A blank line ends an event, a line
 * that starts with a colon is a comment, and several `data` lines make one text with line breaks.
 * `id` and `retry` are read past: nothing here resumes a stream.
 */
export class EventParser {
	private readonly emit: (event: StreamEvent) => void

	/* The end of the last chunk, where it stopped inside a line. */
	private rest = ''

	/* The last chunk ended on a CR, whose LF may open the next one. */
	private endedOnReturn = false

	private name = ''

	private data: string[] = []

	public constructor(emit: (event: StreamEvent) => void) {
		this.emit = emit
	}

	public feed(chunk: string): void {
		if (chunk === '') {
			return
		}

		// The LF of a CR LF that the network cut in two belongs to the line end already read
		const text = this.rest + (this.endedOnReturn && chunk.startsWith('\n') ? chunk.slice(1) : chunk)
		const lines = text.split(/\r\n|\n|\r/u)

		this.rest = lines.pop() ?? ''
		this.endedOnReturn = text.endsWith('\r')

		for (const line of lines) {
			this.read(line)
		}
	}

	private read(line: string): void {
		const colon = line.indexOf(':')

		if (line === '') {
			this.dispatch()
		} else if (colon !== 0) {
			// Past a colon at the start, which makes the line a comment: the stream's heartbeat
			const field = colon === -1 ? line : line.slice(0, colon)
			const value = colon === -1 ? '' : line.slice(colon + 1).replace(/^ /u, '')

			if (field === 'event') {
				this.name = value
			} else if (field === 'data') {
				this.data.push(value)
			}
		}
	}

	/* A blank line ends the event. One that brought no data is none. */
	private dispatch(): void {
		if (this.data.length > 0) {
			this.emit({ name: this.name === '' ? 'message' : this.name, data: this.data.join('\n') })
		}

		this.name = ''
		this.data = []
	}
}
