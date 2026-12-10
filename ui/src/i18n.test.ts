import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';

import { enCore } from '#locales/en/core.ts';
import { enLlmOps } from '#locales/en/llmOps.ts';
import { enMcpTraffic } from '#locales/en/mcpTraffic.ts';
import { enModels } from '#locales/en/models.ts';
import { enPolicies } from '#locales/en/policies.ts';
import { enTools } from '#locales/en/tools.ts';
import { zhCNCore } from '#locales/zh-CN/core.ts';
import { zhCNLlmOps } from '#locales/zh-CN/llmOps.ts';
import { zhCNMcpTraffic } from '#locales/zh-CN/mcpTraffic.ts';
import { zhCNModels } from '#locales/zh-CN/models.ts';
import { zhCNPolicies } from '#locales/zh-CN/policies.ts';
import { zhCNTools } from '#locales/zh-CN/tools.ts';
import zhCNSchema from '#locales/zh-CN.schema.ts';

type NestedRecord = { readonly [key: string]: string | NestedRecord };

function flatten(obj: NestedRecord, prefix = ''): Record<string, string> {
	const out: Record<string, string> = {};
	for (const [key, value] of Object.entries(obj)) {
		const path = prefix ? `${prefix}.${key}` : key;
		if (typeof value === 'string') {
			out[path] = value;
		} else {
			Object.assign(out, flatten(value, path));
		}
	}
	return out;
}

const enFlat = flatten({
	...enCore,
	models: enModels,
	llmOps: enLlmOps,
	mcpTraffic: enMcpTraffic,
	policies: enPolicies,
	tools: enTools
});

const zhFlat = flatten({
	...zhCNCore,
	models: zhCNModels,
	llmOps: zhCNLlmOps,
	mcpTraffic: zhCNMcpTraffic,
	policies: zhCNPolicies,
	tools: zhCNTools
});

function escapePointerSegment(segment: string | number) {
	return String(segment).replaceAll('~', '~0').replaceAll('/', '~1');
}

function collectSchemaDescriptions(node: unknown, pointer = '', out: Record<string, string> = {}) {
	if (!node || typeof node !== 'object') return out;
	if (Array.isArray(node)) {
		for (let i = 0; i < node.length; i += 1) {
			collectSchemaDescriptions(node[i], `${pointer}/${i}`, out);
		}
		return out;
	}
	const record = node as Record<string, unknown>;
	if (typeof record.description === 'string' && record.description.trim()) {
		out[pointer || '/'] = record.description.trim();
	}
	for (const [key, value] of Object.entries(record)) {
		if (key === 'description') continue;
		collectSchemaDescriptions(value, `${pointer}/${escapePointerSegment(key)}`, out);
	}
	return out;
}

function placeholders(text: string) {
	return [...text.matchAll(/\{\{([^}]+)\}\}/g)].map(match => match[1]).sort();
}

function inlineCodeSet(text: string) {
	return [...new Set([...text.matchAll(/`([^`]+)`/g)].map(match => match[1]))].sort();
}

function urlSet(text: string) {
	return [
		...new Set(
			[...text.matchAll(/(?:https?|spiffe):\/\/[^\s)`'"<>]+/g)].map(match =>
				match[0].replace(/[.,;:!?。；，]+$/, '')
			)
		)
	].sort();
}

function mcpMethodSet(text: string) {
	return [
		...new Set(
			[
				...text.matchAll(
					/\b(?:tools|prompts|resources|logging|completion|sampling|roots)\/[a-zA-Z_*]+(?:\/[a-zA-Z_*]+)?/g
				)
			].map(match => match[0])
		)
	].sort();
}

function walkSourceFiles(dir: string, out: string[] = []): string[] {
	for (const entry of readdirSync(dir, { withFileTypes: true })) {
		const full = join(dir, entry.name);
		if (entry.isDirectory()) {
			if (entry.name === 'locales' || entry.name === 'generated') continue;
			walkSourceFiles(full, out);
		} else if (/\.(ts|tsx)$/.test(entry.name) && !entry.name.endsWith('.test.ts')) {
			out.push(full);
		}
	}
	return out;
}

const forbiddenTerms = [
	'法学硕士',
	'女士',
	'防护规则',
	'演练场',
	'速率限制',
	'拨号目标',
	'转储',
	'有界请求暂存'
];

test('en and zh-CN UI catalogs have identical keys and non-empty strings', () => {
	const enKeys = Object.keys(enFlat).sort();
	const zhKeys = Object.keys(zhFlat).sort();
	assert.deepEqual(zhKeys, enKeys);
	for (const key of enKeys) {
		assert.ok(enFlat[key].length > 0, `Empty en value for ${key}`);
		assert.ok(zhFlat[key].length > 0, `Empty zh-CN value for ${key}`);
	}
});

test('UI translations preserve placeholder signatures and avoid multi-positional {{value}}', () => {
	const mismatches: string[] = [];
	const multiValue: string[] = [];
	for (const [key, enText] of Object.entries(enFlat)) {
		const zhText = zhFlat[key];
		const enPh = placeholders(enText);
		const zhPh = placeholders(zhText);
		if (JSON.stringify(enPh) !== JSON.stringify(zhPh)) {
			mismatches.push(`${key}: en=${JSON.stringify(enPh)} zh=${JSON.stringify(zhPh)}`);
		}
		if (enPh.filter(name => name === 'value').length >= 2) {
			multiValue.push(key);
		}
	}
	assert.deepEqual(mismatches, []);
	assert.deepEqual(multiValue, []);
});

test('UI translations preserve inline code, URLs, MCP methods, and glossary rules', () => {
	const issues: string[] = [];
	for (const [key, enText] of Object.entries(enFlat)) {
		const zhText = zhFlat[key];
		if (JSON.stringify(inlineCodeSet(enText)) !== JSON.stringify(inlineCodeSet(zhText))) {
			issues.push(`${key}: inline code mismatch`);
		}
		for (const url of urlSet(enText)) {
			if (!zhText.includes(url)) issues.push(`${key}: missing URL ${url}`);
		}
		for (const method of mcpMethodSet(enText)) {
			if (!zhText.includes(method)) issues.push(`${key}: missing MCP method ${method}`);
		}
		for (const term of forbiddenTerms) {
			if (zhText.includes(term)) issues.push(`${key}: forbidden term "${term}"`);
		}
		const withoutCode = zhText.replace(/`[^`]+`/g, '');
		if (/\bAPI key\b/i.test(withoutCode)) {
			issues.push(`${key}: unlocalized "API key" outside inline code`);
		}
		if (
			(key.startsWith('llmOps.costs.') ||
				key.startsWith('llmOps.logs.') ||
				key.startsWith('llmOps.analytics.') ||
				key.startsWith('llmOps.keys.')) &&
			zhText.includes('令牌')
		) {
			issues.push(`${key}: LLM context uses "令牌" instead of "Token"`);
		}
	}
	assert.deepEqual(issues, []);
});

test('JSON Pointer schema catalog covers 100% of config.json and cel.json descriptions with no orphans', () => {
	const configSchema = JSON.parse(
		readFileSync(join(process.cwd(), '../schema/config.json'), 'utf8')
	);
	const celSchema = JSON.parse(readFileSync(join(process.cwd(), '../schema/cel.json'), 'utf8'));
	const configDescs = collectSchemaDescriptions(configSchema);
	const celDescs = collectSchemaDescriptions(celSchema);

	assert.deepEqual(Object.keys(zhCNSchema.config).sort(), Object.keys(configDescs).sort());
	assert.deepEqual(Object.keys(zhCNSchema.cel).sort(), Object.keys(celDescs).sort());

	const issues: string[] = [];
	for (const [kind, enMap, zhMap] of [
		['config', configDescs, zhCNSchema.config],
		['cel', celDescs, zhCNSchema.cel]
	] as const) {
		for (const [ptr, enText] of Object.entries(enMap)) {
			const zhText = zhMap[ptr];
			if (!zhText?.trim()) {
				issues.push(`${kind}:${ptr}: empty translation`);
				continue;
			}
			if (JSON.stringify(inlineCodeSet(enText)) !== JSON.stringify(inlineCodeSet(zhText))) {
				issues.push(`${kind}:${ptr}: inline code mismatch`);
			}
			for (const url of urlSet(enText)) {
				if (!zhText.includes(url)) issues.push(`${kind}:${ptr}: missing URL ${url}`);
			}
			for (const method of mcpMethodSet(enText)) {
				if (!zhText.includes(method)) issues.push(`${kind}:${ptr}: missing MCP method ${method}`);
			}
			for (const term of forbiddenTerms) {
				if (zhText.includes(term)) issues.push(`${kind}:${ptr}: forbidden term "${term}"`);
			}
		}
	}
	assert.deepEqual(issues, []);
});

test('all static tr() calls reference valid keys in en catalog', () => {
	const files = walkSourceFiles(join(process.cwd(), 'src'));
	const missing: string[] = [];
	const keySet = new Set(Object.keys(enFlat));
	for (const file of files) {
		const content = readFileSync(file, 'utf8');
		for (const match of content.matchAll(/\btr\(\s*'([^']+)'/g)) {
			const key = match[1];
			if (!keySet.has(key) && !keySet.has(`${key}_one`) && !keySet.has(`${key}_other`)) {
				missing.push(`${file}: ${key}`);
			}
		}
	}
	assert.deepEqual(missing, []);
});
