#!/usr/bin/env node
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import Ajv from 'ajv/dist/2020.js';
import standalone from 'ajv/dist/standalone/index.js';
import { build } from 'vite';

import { demoConfig } from '../src/demo/data.ts';

// Build one offline HTML file for GitHub's PR artifact viewer. The ordinary demo
// build in viteDemo.ts already inlines the UI, styles and assets. This wrapper
// adds the review tabs and mock data, compiles validation ahead of time, then
// adapts startup for a viewer that inserts the file into an existing document.
const usage = `Usage: node ui/scripts/pr-demo.mjs [guide.json|-] [output.html]

Paths are relative to your working directory. Use - to read JSON from stdin.
By default, build ui/out/pr-demo.html without review tabs.
Pass ui/scripts/pr-review-guide.example.json to include the example tabs.`;
const [input, destination, extra] = process.argv.slice(2);
if (input === '--help' || input === '-h') {
	console.log(usage);
	process.exit(0);
}
if (extra !== undefined) throw Error(usage);
// Resolve caller-supplied paths before switching to the UI directory for Vite.
// Keep the artifact out of dist because Rust embeds that entire directory.
const ui = fileURLToPath(new URL('../', import.meta.url));
const outputPath = destination ? resolve(destination) : resolve(ui, 'out/pr-demo.html');
if (!/\.html?$/i.test(outputPath)) throw Error('Expected an HTML output path');
if (outputPath.startsWith(resolve(ui, 'dist') + sep))
	throw Error('ui/dist is embedded in the Rust binary. Choose an output path outside ui/dist.');
const options =
	input === undefined ? {} : JSON.parse(readFileSync(input === '-' ? 0 : input, 'utf8'));
// The review bar uses each path (including query and hash) as its tab identity.
// The patch belongs to the mock backend and is shared across all tabs.
const { configPatch = {}, ...guide } = options;
if (
	input !== undefined &&
	(!guide.title ||
		!Array.isArray(guide.stops) ||
		!guide.stops.length ||
		guide.stops.some(stop => !stop.title || !stop.hint || !/^\/[a-z]/.test(stop.path)) ||
		new Set(guide.stops.map(stop => stop.path)).size !== guide.stops.length)
) {
	throw Error('Expected a guide title and unique internal links with title, path and hint');
}

// Apply JSON Merge Patch to the initial sample only. Following a link never resets edits.
// Objects merge recursively, arrays replace the whole list and null removes a key.
function merge(base, patch) {
	if (!patch || typeof patch !== 'object' || Array.isArray(patch)) return patch;
	const next = { ...base };
	for (const [key, value] of Object.entries(patch)) {
		if (value === null) delete next[key];
		else Object.defineProperty(next, key, { enumerable: true, value: merge(next[key], value) });
	}
	return next;
}
const seed = merge(demoConfig, configPatch);

// A validator checks a value against the gateway's JSON schema. Ajv normally
// generates JavaScript functions in the browser, which requires unsafe-eval.
// GitHub blocks that, so run Ajv in Node and bundle the resulting functions.
function validators() {
	const schema = JSON.parse(readFileSync('src/generated/schema.json', 'utf8'), (_, node) => {
		// An empty enum has no valid values. Express that as an always-failing
		// schema (not {}) so Ajv can compile it.
		if (Array.isArray(node?.enum) && !node.enum.length) {
			delete node.enum;
			delete node.type;
			node.not = {};
		}
		return node;
	});
	const ajv = new Ajv({
		allErrors: true,
		strict: false,
		validateFormats: false,
		inlineRefs: false,
		code: { source: true, esm: true }
	});
	ajv.addSchema(schema, 'config');
	if (!ajv.validate('config', seed))
		throw Error(`Invalid demo configuration: ${ajv.errorsText(ajv.errors?.slice(0, 5))}`);
	// The YAML editor checks the whole document. Forms also validate individual
	// definitions and policy fields. Give each check a legal JS export name and
	// keep a lookup by the schema path that configValidation.ts already uses.
	const refs = { gateway: 'config' };
	const paths = {};
	function add(path) {
		const name = `check${Object.keys(refs).length}`;
		refs[name] = `config#/${path}`;
		paths[path] = name;
	}
	for (const [name, def] of Object.entries(schema.$defs)) {
		add(`$defs/${name}`);
		if (/Policy|Policies/.test(name)) {
			for (const key of Object.keys(def.properties ?? {})) add(`$defs/${name}/properties/${key}`);
		}
	}
	// Even in ESM mode Ajv emits require() for some runtime helpers. Convert
	// those to static imports so Vite can include the helpers in the offline file.
	const imports = new Map();
	const source = standalone(ajv, refs).replace(/require\("([^"]+)"\)\.default/g, (_, path) => {
		if (!imports.has(path)) imports.set(path, `helper${imports.size}`);
		return imports.get(path);
	});
	if (source.includes('require(')) throw Error('Unexpected Ajv dependency');
	return (
		[...imports].map(([path, name]) => `import ${name} from "${path}.js";`).join('\n') +
		'\n' +
		source +
		'\nexport const checks = {' +
		Object.entries(paths)
			.map(([path, name]) => `${JSON.stringify(path)}:${name}`)
			.join(',') +
		'};'
	);
}

// Vite loads the UI config and plugins relative to the UI workspace.
process.chdir(ui);
await import('./generate-schema.mjs');
const result = await build({
	// Reserve stdout for the artifact path so callers can use command substitution.
	logLevel: 'warn',
	mode: 'demo',
	define: {
		'import.meta.env.PR_DEMO': 'true',
		'import.meta.env.PR_REVIEW_GUIDE': JSON.stringify(input === undefined ? null : guide),
		'import.meta.env.PR_DEMO_CONFIG': JSON.stringify(seed)
	},
	// Keep demo.html in memory. Only the final viewer-ready file goes to disk.
	build: { write: false },
	plugins: [
		{
			name: 'pr-demo-standalone-validation',
			enforce: 'pre',
			// Expose the generated code as a Vite virtual module. The leading NUL
			// marks the resolved ID as internal so Vite skips filesystem resolution.
			resolveId(id) {
				if (id === 'virtual:pr-validators') return `\0${id}`;
			},
			load(id) {
				if (id === '\0virtual:pr-validators') return validators();
			},
			transform(code, id) {
				if (!id.endsWith('/src/configValidation.ts')) return;
				// Use the actual subschema for errors. The normal UI also compiles a
				// dynamically narrowed variant to prioritize messages for invalid forms.
				// These two replacements track the whole-config and form checks in
				// configValidation.ts. Update them together if that file changes.
				const output = code
					.replace(
						/async function getValidator\(\)[\s\S]*?export type ConfigValueError/,
						`
					import { gateway, checks } from 'virtual:pr-validators';
					function getValidator() { return gateway; }
					export type ConfigValueError`
					)
					.replace(
						/if \(!subschemaAjv\)[\s\S]*?if \(validate\(value\)\)/,
						`
					const validate = checks[path.join('/')];
					if (!validate) throw Error('Missing form schema ' + path.join('/'));
					if (validate(value))`
					);
				// Fail at build time if either runtime compiler survived the rewrite.
				if (output.includes('new Ajv2020') || output.includes('subschemaAjv'))
					throw Error('Unexpected validation source');
				return output;
			}
		}
	]
});
// GitHub inserts the artifact as an HTML fragment, so its script tags stay
// inert. Extract the inline scripts from the known viteDemo.ts output and
// run them together from the image load handler below.
const scripts = [];
const html = result.output
	.find(file => file.fileName === 'demo.html')
	.source.replace(/<script([^>]*)>([\s\S]*?)<\/script>/g, (_, attrs, js) => {
		scripts.push({ module: attrs.includes('type="module"'), js });
		return '';
	});
if (scripts.filter(s => s.module).length !== 1) throw Error('Expected a single demo module');

// This function is embedded as source in the HTML and runs in the browser
// before the app starts. Keep it independent of all build-time variables.
function setup() {
	// Reading storage itself can throw in a sandboxed iframe. Give the UI a
	// per-page fallback for preferences when the browser denies access.
	for (const name of ['localStorage', 'sessionStorage']) {
		try {
			if (window[name]) continue;
		} catch {}
		const items = new Map();
		Object.defineProperty(window, name, {
			value: {
				get length() {
					return items.size;
				},
				key(i) {
					return [...items.keys()][i] ?? null;
				},
				getItem(k) {
					return items.get(String(k)) ?? null;
				},
				setItem(k, v) {
					items.set(String(k), String(v));
				},
				removeItem(k) {
					items.delete(String(k));
				},
				clear() {
					items.clear();
				}
			}
		});
	}
	// The router can produce srcdoc#/path for an iframe. Restore the about:
	// scheme so a hash change stays on the iframe's own document.
	if (location.href.startsWith('about:srcdoc')) {
		for (const method of ['pushState', 'replaceState']) {
			const original = History.prototype[method];
			History.prototype[method] = function (state, title, url) {
				if (typeof url === 'string' && url.startsWith('srcdoc#')) url = `about:${url}`;
				return original.call(this, state, title, url);
			};
		}
	}
}

// Preserve browser execution order (classic scripts before the deferred app
// module). An inline event handler is classic JS, where import.meta is invalid.
const code = scripts
	.sort((a, b) => Number(a.module) - Number(b.module))
	.map(s => s.js)
	.join('\n;\n')
	.replaceAll('import.meta.url', 'window.location.href')
	.replaceAll('import.meta.resolve', 'undefined');
// The inline image loads without a network request or a user click. Its event
// handler can see element and document properties before window globals, so
// pass the browser APIs explicitly and isolate the bundle in a strict function.
const handler = `this.onload=null;try{(function(URL,location,history,open,close,fetch){
'use strict';(${setup})();${code}
})(window.URL,window.location,window.history,window.open,window.close,window.fetch)}
catch(e){document.getElementById('root').textContent=e.message;console.error(e)}`;
// Escape for a double-quoted HTML attribute. Use a replacement callback below
// so String.replace leaves any dollar sequences in the bundle untouched.
const attr = handler.replaceAll('&', '&amp;').replaceAll('"', '&quot;').replaceAll('<', '&lt;');
const output = html.replace(
	'<div id="root"></div>',
	() =>
		`<div id="root">Loading Agentgateway…</div><img hidden alt="" src="data:image/gif;base64,R0lGODlhAQABAAD/ACwAAAAAAQABAAACADs=" onload="${attr}">`
);
mkdirSync(dirname(outputPath), { recursive: true });
writeFileSync(outputPath, output);
console.log(outputPath);
