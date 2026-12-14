import './mapping-table.element'

/** A file as the wrapper renders it: the proposal, and the choice the page starts with. */
export interface Row {
	id: string
	proposed: string
}

const TARGETS = [
	{ value: '101', label: 'S01E01 · Pilot Light' },
	{ value: '102', label: 'S01E02 · The Long Way Home' },
	{ value: '103', label: 'S01E03 · Low Tide' },
	{ value: '103+104', label: 'S01E03–E04 · Low Tide / Static', episodes: '103 104' },
	{ value: 'empty', label: 'An option that lists no episode', episodes: '' },
	{ value: 'garbled', label: 'An option with a garbled list', episodes: '103 <104>' },
]

/* The options, with the proposal `selected` as the server marks it. */
function optionsFor(proposed: string): string {
	function option(value: string, label: string, episodes?: string): string {
		const listed = episodes === undefined ? '' : ` data-episodes="${episodes}"`
		const selected = value === proposed ? ' selected' : ''

		return `<option value="${value}"${listed}${selected}>${label}</option>`
	}

	return `${option('skip', 'Do not import')}<optgroup label="Season 1">${TARGETS.map((target) =>
		option(target.value, target.label, target.episodes),
	).join('')}</optgroup>`
}

function rowMarkup(row: Row, prefix: string): string {
	const id = `${prefix}-${row.id}`

	return `
		<tr data-file="${row.id}">
			<th scope="row">${row.id}.mkv</th>
			<td>
				<label for="${id}" class="sr-only">Episode for ${row.id}.mkv</label>
				<select
					id="${id}"
					name="target[${row.id}]"
					data-slot="mapping-table-select"
					data-row="${row.id}"
					data-proposed="${row.proposed}"
					data-conflict-note="${id}-conflict"
				>${optionsFor(row.proposed)}</select>
				<span id="${id}-conflict" hidden>Another file is mapped to this episode.</span>
			</td>
		</tr>
	`
}

/** The markup the wrapper renders for these rows, before the element upgrades it. */
export function tableMarkup(rows: Row[], prefix = 'm'): string {
	return `
		<table>
			<caption>Files</caption>
			<thead><tr><th scope="col">File</th><th scope="col">Episode</th></tr></thead>
			<tbody>${rows.map((row) => rowMarkup(row, prefix)).join('')}</tbody>
		</table>
		<p data-slot="mapping-table-summary" aria-live="polite">The server’s summary</p>
		<button type="button" hidden data-mapping-reset>Reset to proposal</button>
	`
}

/*
 * Happy DOM passes over `selected` on an option inside an `<optgroup>`, which a browser honours:
 * each select is set to its proposal before the table is put on the page.
 */
export function showProposals(host: HTMLElement): void {
	for (const select of host.querySelectorAll('select')) {
		select.value = select.dataset.proposed ?? ''
	}
}

interface Mounted {
	host: HTMLElementTagNameMap['oc-mapping-table']
	form: HTMLFormElement
	approve: HTMLButtonElement
}

/** A table, not yet on the page, with the server's markup for these rows. */
export function createTable(rows: Row[], prefix = 'm'): HTMLElementTagNameMap['oc-mapping-table'] {
	const host = document.createElement('oc-mapping-table')

	host.innerHTML = tableMarkup(rows, prefix)
	showProposals(host)

	return host
}

/**
 * Puts a form with the table and an approve button on the page, where the table upgrades. The
 * button can come disabled, as the server or another component may have left it.
 */
export function mountTable(rows: Row[], { disabled = false } = {}): Mounted {
	const form = document.createElement('form')
	const host = createTable(rows)
	const approve = document.createElement('button')

	form.method = 'post'
	approve.type = 'submit'
	approve.disabled = disabled
	approve.textContent = 'Approve'
	form.append(host, approve)
	document.body.append(form)

	return { host, form, approve }
}

/** The select of one file. */
export function selectOf(host: HTMLElement, id: string): HTMLSelectElement {
	const select = host.querySelector<HTMLSelectElement>(`select[data-row="${id}"]`)

	if (select === null) {
		throw new Error(`No select for ${id}`)
	}

	return select
}

/** Chooses a value as the reader does: the select changes, and says so. */
export function choose(select: HTMLSelectElement, value: string): void {
	select.value = value
	select.dispatchEvent(new Event('change', { bubbles: true }))
}

/** The summary's text. */
export function summaryOf(host: HTMLElement): string {
	return host.querySelector('[data-slot="mapping-table-summary"]')?.textContent ?? ''
}

/* Lets the mutation observer and the checks it queued run, with no timer another spec may fake. */
export async function settle(): Promise<void> {
	await Promise.resolve()
	await Promise.resolve()
}

/*
 * Happy DOM does not tie a control to the form its `form` attribute names, as a browser does: the
 * form's `elements` is made to list such controls too.
 */
export function tieByFormAttribute(form: HTMLFormElement): void {
	Object.defineProperty(form, 'elements', {
		configurable: true,
		get: () => [
			...form.querySelectorAll('button, input, select, textarea'),
			...form.ownerDocument.querySelectorAll(`[form="${form.id}"]:not(form *)`),
		],
	})
}
