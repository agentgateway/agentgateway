import { readFileSync } from 'node:fs';
import type { Plugin } from 'vite';

export function demoPlugin(): Plugin {
	return {
		name: 'agentgateway-demo',
		enforce: 'pre',
		config: () => ({
			build: {
				outDir: 'out/demo',
				copyPublicDir: false,
				assetsInlineLimit: () => true,
				cssCodeSplit: false,
				modulePreload: false,
				rolldownOptions: { output: { codeSplitting: false } }
			}
		}),
		transform(code, id) {
			// Adapt direct browser URL reads and writes in page-level controls only.
			if (
				/\/src\/(drawerRouteState|pages\/(models\/modelRouteState|Policies|TrafficRoutes|Logs|Playground))\.tsx?$/.test(
					id
				)
			) {
				const page = code
					.replaceAll('window.location.', 'demoLocation().')
					.replace(
						/History\.prototype\.(pushState|replaceState)\.call\(window\.history, null, '', /g,
						"demoNavigate('$1', "
					)
					.replace(/window\.history\.(pushState|replaceState)\(null, '', /g, "demoNavigate('$1', ");
				return `import { demoLocation, demoNavigate } from '@/demo/navigation';\n${page}`;
			}
			if (id.endsWith('/src/monacoWorkers.ts')) {
				return code.replaceAll('?worker', '?worker&inline');
			}
		},
		transformIndexHtml: {
			order: 'pre',
			handler(html) {
				const icon = readFileSync(new URL('./public/favicon.svg', import.meta.url));
				return html
					.replace('%BASE_URL%favicon.svg', `data:image/svg+xml;base64,${icon.toString('base64')}`)
					.replace('<title>agentgateway</title>', '<title>Agentgateway Demo</title>');
			}
		},
		generateBundle: {
			order: 'post',
			handler(_options, bundle) {
				const html = bundle['index.html'];
				if (html?.type !== 'asset' || typeof html.source !== 'string') {
					this.error('Missing demo HTML');
				}
				const script = Object.values(bundle).find(file => file.type === 'chunk' && file.isEntry);
				const styles = Object.values(bundle).find(file => file.fileName.endsWith('.css'));
				if (
					script?.type !== 'chunk' ||
					styles?.type !== 'asset' ||
					typeof styles.source !== 'string'
				) {
					this.error('Missing demo script or stylesheet');
				}
				const scriptTag = /<script type="module"[^>]* src="[^"]+"><\/script>/;
				const stylesheetTag = /<link rel="stylesheet"[^>]* href="[^"]+">/;
				if (!scriptTag.test(html.source) || !stylesheetTag.test(html.source)) {
					this.error('Missing demo asset tags');
				}
				// HTML parsing replaces literal NULs, including the YAML parser's end marker.
				const scriptCode = script.code
					.replaceAll('\0', '\\x00')
					.replace(/<(?=\/?script\b|!--)/gi, '\\x3c');
				const css = styles.source.replace(/<\/style/gi, '<\\/style');
				const source = html.source
					.replace(scriptTag, () => `<script type="module">${scriptCode}</script>`)
					.replace(stylesheetTag, () => `<style>${css}</style>`);
				delete bundle[html.fileName];
				delete bundle[script.fileName];
				delete bundle[styles.fileName];
				if (Object.keys(bundle).length) {
					this.error(`Unexpected demo assets: ${Object.keys(bundle).join(', ')}`);
				}
				this.emitFile({ type: 'asset', fileName: 'demo.html', source });
			}
		}
	};
}
