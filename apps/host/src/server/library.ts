import type { ActiveAnswer } from '@octarr/core/api/downloads-active'
import type { ContentAnswer, ContentKind } from '@octarr/core/api/healer-content'
import type { ContentDetail } from '@octarr/core/api/healer-content-detail'
import {
	type Answer,
	engineTransport,
	type Transport,
	withQuery,
} from '@octarr/core/server/engine/transport'

/** What names a title: an app's own id is only its own. */
export interface TitleKey {
	app: string
	kind: ContentKind
	id: string
}

/** The engine's calls the library on Home is drawn from. */
export interface LibraryApi {
	/** One page of the movies and shows the query asks for, each with its status. */
	content: (request: Request, query: URLSearchParams) => Promise<Answer<ContentAnswer>>
	/** One title, down to each episode of a show. */
	title: (request: Request, title: TitleKey) => Promise<Answer<ContentDetail>>
	/** Every transfer still under way, with its speed. */
	active: (request: Request) => Promise<Answer<ActiveAnswer>>
}

export function createLibraryApi({ get }: Transport): LibraryApi {
	return {
		content: async (request, query) => get(request, withQuery('healer/content', query)),
		title: async (request, { app, kind, id }) =>
			get(request, `healer/content/${encodeURIComponent(app)}/${kind}/${encodeURIComponent(id)}`),
		active: async (request) => get(request, 'downloads/active'),
	}
}

let api: LibraryApi | undefined

/** The library API of the engine that started this process. */
export function libraryApi(): LibraryApi {
	api ??= createLibraryApi(engineTransport())

	return api
}
