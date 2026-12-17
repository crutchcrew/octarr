import { describe, expect, it } from 'bun:test'

import { appOf, fieldsOf, formOf, freeName, trialProblem, usualAddress } from './apps-form'

describe('apps form', () => {
	it('asks each kind only for what it signs in with', () => {
		expect(fieldsOf('nothing').secret).toBeNull()
		expect(fieldsOf('key')).toMatchObject({ username: false, secret: 'API key', required: true })
		expect(fieldsOf('optional_login')).toMatchObject({ username: true, required: false })
		expect(fieldsOf('key_or_login').secret).toBe('Token or password')
	})

	it('starts a new app from the usual address and a name nothing has', () => {
		expect(usualAddress({ kind: 'sonarr', title: 'Sonarr', asks: 'key', port: 8989 })).toBe(
			'http://sonarr:8989',
		)
		expect(freeName('sonarr', [])).toBe('sonarr')
		expect(freeName('sonarr', ['sonarr', 'radarr'])).toBe('sonarr-2')
		expect(freeName('sonarr', ['sonarr', 'sonarr-2'])).toBe('sonarr-3')
	})

	it('reads a posted form, trimming the address and never the password', () => {
		const form = new FormData()

		form.set('kind', 'transmission')
		form.set('name', ' daemon ')
		form.set('url', ' http://daemon.example:9091 ')
		form.set('username', 'me')
		form.set('secret', ' ends in a space ')
		form.set('keep', 'yes')
		form.set('replace', 'yes')

		expect(appOf(form)).toEqual({
			kind: 'transmission',
			name: 'daemon',
			url: 'http://daemon.example:9091',
			username: 'me',
			secret: ' ends in a space ',
			keep: true,
			replace: true,
		})
		// A form that adds an app says neither: it never takes the place of a saved one
		expect(appOf(new FormData())).toMatchObject({ keep: false, replace: false })
	})

	it('changes a saved app from all it has but its credential', () => {
		const form = formOf({
			name: 'sonarr',
			kind: 'sonarr',
			url: 'http://sonarr.example:8989',
			credential: 'saved',
			problem: null,
			updatedAt: 1000,
		})

		expect(form).toEqual({
			kind: 'sonarr',
			name: 'sonarr',
			url: 'http://sonarr.example:8989',
			username: '',
			secret: '',
			keep: true,
			replace: true,
		})
	})

	it('says in words why a try failed, and nothing when it worked', () => {
		const failed = { works: false, drift: false }

		expect(trialProblem({ works: true, error: null, drift: false })).toBeNull()
		expect(trialProblem({ ...failed, error: 'auth' })).toContain('turned the key or password down')
		expect(trialProblem({ ...failed, error: 'connect' })).toContain('Nothing answers')
		expect(trialProblem({ ...failed, error: 'something_new' })).toBe(
			'It did not answer as expected.',
		)
		expect(trialProblem({ ...failed, error: null })).toBe('It did not answer as expected.')
	})
})
