import { BlockList, isIP } from 'node:net'

const MAPPED_IPV4 = /^::ffff:(?<high>[\da-f]{1,4}):(?<low>[\da-f]{1,4})$/u

/**
 * One spelling for each address, so a client isn't counted under several: IPv6 in its shortest
 * form, and an IPv4 address that a dual-stack socket reports as IPv6 (`::ffff:10.0.0.1`) as IPv4.
 * Anything that isn't an address comes back as it was.
 */
export function canonicalAddress(address: string): string {
	if (isIP(address) !== 6) {
		return address
	}

	// The URL parser writes the shortest form. A zone (`%eth0`) names an interface, not an address.
	const [bare = ''] = address.split('%')
	const shortest = new URL(`http://[${bare}]`).hostname.slice(1, -1)
	const mapped = MAPPED_IPV4.exec(shortest)?.groups

	if (mapped === undefined) {
		return shortest
	}

	const high = Number.parseInt(mapped.high, 16)
	const low = Number.parseInt(mapped.low, 16)

	return [Math.floor(high / 256), high % 256, Math.floor(low / 256), low % 256].join('.')
}

/** What is wrong with one `OCTARR_TRUST_PROXY` entry, or null when it is an address or a network. */
export function trustEntryProblem(entry: string): string | null {
	const parts = entry.split('/')
	const [address = ''] = parts
	const prefix = parts.at(1)
	const version = isIP(address)

	if (version === 0 || parts.length > 2) {
		return `"${entry}" is not an IP address or a network such as 10.0.0.0/24`
	}

	if (
		prefix !== undefined &&
		!(/^\d+$/u.test(prefix) && Number(prefix) <= (version === 6 ? 128 : 32))
	) {
		return `"${entry}" has a prefix length that doesn't fit its address`
	}

	return null
}

/** The proxies whose `X-Forwarded-For` is believed, from entries that passed `trustEntryProblem`. */
export function trustList(entries: readonly string[]): BlockList {
	const list = new BlockList()

	for (const entry of entries) {
		const parts = entry.split('/')
		const [address = ''] = parts
		const prefix = parts.at(1)
		const type = isIP(address) === 6 ? 'ipv6' : 'ipv4'

		if (prefix === undefined) {
			list.addAddress(address, type)
		} else {
			list.addSubnet(address, Number(prefix), type)
		}
	}

	return list
}

function isTrusted(address: string, list: BlockList): boolean {
	const version = isIP(address)

	return version !== 0 && list.check(address, version === 6 ? 'ipv6' : 'ipv4')
}

/**
 * The address a request is counted under: the socket peer, or, when the peer is a trusted proxy,
 * the nearest `X-Forwarded-For` hop that isn't one. Without this every visitor behind a proxy shares
 * the proxy's address, and one of them could use up the sign-in attempts of all the others.
 *
 * Read from the right, so a client can't pick its own address by sending the header itself, and
 * believed only from a listed proxy, so nobody can when there is no proxy at all.
 */
export function clientAddress(request: Request, peer: string, trusted: BlockList): string {
	const direct = canonicalAddress(peer)

	if (!isTrusted(direct, trusted)) {
		return direct
	}

	const hops = (request.headers.get('X-Forwarded-For') ?? '')
		.split(',')
		.map((hop) => canonicalAddress(hop.trim()))
		.filter(Boolean)

	for (const hop of hops.toReversed()) {
		if (isIP(hop) === 0) {
			return direct
		}

		if (!isTrusted(hop, trusted)) {
			return hop
		}
	}

	return direct
}
