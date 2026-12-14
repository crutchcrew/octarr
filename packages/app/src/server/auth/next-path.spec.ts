import { describe, expect, it } from 'bun:test'

import { safeNextPath, signInPath } from './next-path'

describe('next path', () => {
	it('keeps a path on this site, with its query', () => {
		expect(safeNextPath('/settings/account?tab=security')).toBe('/settings/account?tab=security')
	})

	it('sends anything that could leave the site to the home page', () => {
		const hostile = [
			null,
			'',
			'settings',
			'https://evil.example/',
			'//evil.example/',
			String.raw`/\evil.example`,
			'/.//evil.example',
			'/path\nwith-newline',
			// oxlint-disable-next-line eslint/no-script-url -- A hostile value the function must refuse
			'javascript:alert(1)',
		]

		for (const value of hostile) {
			expect(safeNextPath(value)).toBe('/')
		}
	})

	it('keeps an encoded slash encoded, so it stays a path on this site', () => {
		expect(safeNextPath('/%2e/%2fevil.example')).toBe('/%2fevil.example')
	})

	it('builds the sign-in address that returns to a page', () => {
		expect(signInPath(new URL('https://octarr.example/settings/account?a=1'))).toBe(
			'/login?next=%2Fsettings%2Faccount%3Fa%3D1',
		)
		expect(signInPath(new URL('https://octarr.example/'))).toBe('/login')
	})
})
