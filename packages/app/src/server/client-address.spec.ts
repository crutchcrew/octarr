import { describe, expect, it } from 'bun:test'

import { canonicalAddress, clientAddress, trustEntryProblem, trustList } from './client-address'

function request(forwarded?: string): Request {
	return new Request('http://localhost/login', {
		headers: forwarded === undefined ? {} : { 'X-Forwarded-For': forwarded },
	})
}

describe('client address', () => {
	it('is the socket peer when no proxy is trusted, whatever the header says', () => {
		expect(clientAddress(request('203.0.113.9'), '10.0.0.5', trustList([]))).toBe('10.0.0.5')
	})

	it('ignores the header from a peer that is not a trusted proxy', () => {
		const trusted = trustList(['10.0.0.2'])

		expect(clientAddress(request('203.0.113.9'), '10.0.0.5', trusted)).toBe('10.0.0.5')
	})

	it('takes the nearest hop that is not a trusted proxy', () => {
		const trusted = trustList(['10.0.0.0/24'])

		expect(clientAddress(request('203.0.113.9'), '10.0.0.2', trusted)).toBe('203.0.113.9')
		expect(clientAddress(request('203.0.113.9, 10.0.0.3'), '10.0.0.2', trusted)).toBe('203.0.113.9')
	})

	it('does not believe an address the client put in front of the real one', () => {
		const trusted = trustList(['10.0.0.2'])

		expect(clientAddress(request('1.2.3.4, 203.0.113.9'), '10.0.0.2', trusted)).toBe('203.0.113.9')
	})

	it('falls back to the peer when the header is missing, all proxies or not an address', () => {
		const trusted = trustList(['10.0.0.2'])

		expect(clientAddress(request(), '10.0.0.2', trusted)).toBe('10.0.0.2')
		expect(clientAddress(request('10.0.0.2'), '10.0.0.2', trusted)).toBe('10.0.0.2')
		expect(clientAddress(request('203.0.113.9, nonsense'), '10.0.0.2', trusted)).toBe('10.0.0.2')
	})

	it('reads an IPv4 peer that a dual-stack socket reports as IPv6', () => {
		const trusted = trustList(['10.0.0.2'])

		expect(clientAddress(request('203.0.113.9'), '::ffff:10.0.0.2', trusted)).toBe('203.0.113.9')
		expect(clientAddress(request(), '::ffff:10.0.0.5', trusted)).toBe('10.0.0.5')
	})

	it('gives every spelling of one address the same result', () => {
		const spellings = ['2001:db8::1', '2001:0db8:0000:0000:0000:0000:0000:0001', '2001:DB8:0:0::1']

		expect(new Set(spellings.map((spelling) => canonicalAddress(spelling)))).toEqual(
			new Set(['2001:db8::1']),
		)
		expect(canonicalAddress('::ffff:10.0.0.2')).toBe('10.0.0.2')
		expect(canonicalAddress('::ffff:a00:2')).toBe('10.0.0.2')
		expect(canonicalAddress('fe80::1%en0')).toBe('fe80::1')
		expect(canonicalAddress('10.0.0.2')).toBe('10.0.0.2')
		expect(canonicalAddress('nonsense')).toBe('nonsense')
	})

	it('counts a forwarded address the same however the proxy spelled it', () => {
		const trusted = trustList(['10.0.0.2'])
		const long = request('2001:0db8:0000:0000:0000:0000:0000:0001')

		expect(clientAddress(long, '10.0.0.2', trusted)).toBe('2001:db8::1')
		expect(clientAddress(request('::ffff:cb00:7109'), '::ffff:a00:2', trusted)).toBe('203.0.113.9')
	})

	it('trusts IPv6 addresses and networks', () => {
		const trusted = trustList(['fd00::/8'])

		expect(clientAddress(request('2001:db8::1'), 'fd00::2', trusted)).toBe('2001:db8::1')
	})

	it('accepts addresses and networks as entries and refuses the rest', () => {
		for (const entry of ['10.0.0.2', '10.0.0.0/24', '::1', 'fd00::/8']) {
			expect(trustEntryProblem(entry)).toBeNull()
		}

		for (const entry of [
			'proxy.lan',
			'10.0.0.0/33',
			'10.0.0.0/',
			'10.0.0.0/8/8',
			'fd00::/129',
			'',
		]) {
			expect(trustEntryProblem(entry)).not.toBeNull()
		}
	})
})
