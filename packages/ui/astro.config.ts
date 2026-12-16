import tailwindcss from '@tailwindcss/vite'
import { defineConfig } from 'astro/config'
import astrobook from 'astrobook'

// This config serves the Astrobook story site and lets astro check read the package
export default defineConfig({
	integrations: [
		astrobook({
			title: 'octarr UI',
			directory: 'src',
			css: ['./src/stories/astrobook.css'],
		}),
	],
	vite: { plugins: [tailwindcss()] },
	server: { port: 6006 },
})
