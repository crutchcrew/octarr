import { GlobalRegistrator } from '@happy-dom/global-registrator'

// The specs of the project's own elements run against Happy DOM, registered once for every spec
// file. The address gives the page an origin to compare against
GlobalRegistrator.register({ url: 'http://octarr.test/' })
