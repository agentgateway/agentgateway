import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { canonicalProviderName, providerNames } from '#providerName.ts';

function schemaProviderSpellings(): string[] {
	const schema = JSON.parse(
		readFileSync(new URL('../../schema/config.json', import.meta.url), 'utf8')
	) as { $defs: Record<string, unknown> };
	const spellings = new Set<string>();
	const visit = (node: unknown) => {
		if (!node || typeof node !== 'object') return;
		const record = node as Record<string, unknown>;
		if (typeof record.$ref === 'string') visit(schema.$defs[record.$ref.replace('#/$defs/', '')]);
		if (Array.isArray(record.enum)) for (const value of record.enum) spellings.add(String(value));
		// Object providers (custom, reference) are keyed, not spelled.
		for (const [key, child] of Object.entries(record)) if (key !== 'properties') visit(child);
	};
	visit(schema.$defs.LocalModelAIProvider);
	return [...spellings];
}

test('every provider spelling the schema accepts selects a provider option', () => {
	const spellings = schemaProviderSpellings();
	assert.ok(spellings.includes('openAI'));
	for (const spelling of spellings) {
		assert.ok(
			providerNames.includes(canonicalProviderName(spelling) as never),
			`${spelling} has no provider option`
		);
	}
});

test('canonical names are left as they are', () => {
	assert.equal(canonicalProviderName('openAI'), 'openai');
	assert.equal(canonicalProviderName('openai'), 'openai');
	assert.equal(canonicalProviderName('anthropic'), 'anthropic');
});
