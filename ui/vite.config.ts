import { fileURLToPath, URL } from 'node:url';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

import { demoPlugin } from './viteDemo.ts';

export default defineConfig(({ command, mode }) => ({
	// Prod builds use relative asset paths and let the server's <base> decide where the UI lives.
	base: mode === 'e2e' ? '/' : command === 'build' ? './' : '/ui/',
	plugins: [
		react(),
		...(mode === 'demo' ? [demoPlugin()] : []),
		{
			name: 'ui-trailing-slash',
			configureServer(server) {
				server.middlewares.use((req, res, next) => {
					if (req.url !== '/ui') return next();
					res.writeHead(302, { Location: '/ui/' }).end();
				});
			}
		}
	],
	resolve: {
		alias: {
			'@': fileURLToPath(new URL('./src', import.meta.url)),
			'monaco-editor/esm/vs/editor/editor.worker.js': 'monaco-editor/editor/editor.worker.js',
			'path-browserify': fileURLToPath(new URL('./src/pathBrowserifyEsm.ts', import.meta.url))
		}
	},
	build: {
		// Skip unused re-exports from large libraries such as lucide-react.
		rolldownOptions: { experimental: { lazyBarrel: true } },
		emptyOutDir: true,
		reportCompressedSize: false,
		sourcemap: false,
		chunkSizeWarningLimit: 5000
	},
	server: {
		host: '0.0.0.0',
		port: 19000,
		// Playground traffic uses the gateway listener, separate from the admin API.
		proxy:
			mode === 'development'
				? {
						'^/(mcp|v1/chat/completions)([/?]|$)': {
							target: process.env.VITE_AGENTGATEWAY_PLAYGROUND ?? 'http://localhost:4000',
							changeOrigin: true
						}
					}
				: undefined
	},
	preview: {
		host: mode === 'e2e' ? '127.0.0.1' : '0.0.0.0',
		port: 19100
	}
}));
