import assert from 'node:assert/strict';
import { globSync, readFileSync } from 'node:fs';
import { test } from 'node:test';

test('secret fields avoid browser password prompts', () => {
	const cwd = new URL('../', import.meta.url);
	for (const file of globSync('**/*.{ts,tsx}', { cwd, exclude: ['**/*.test.ts', '**/*.d.ts'] })) {
		assert.doesNotMatch(
			readFileSync(new URL(file, cwd), 'utf8').replace(/^\s*\/\/.*$/gm, ''),
			/\bInput\.Password\b|\b(?:type|autoComplete)\s*[:=]\s*\{?\s*['"`](?:new-|current-)?password['"`]/i,
			`${file}: use SecretInput for secrets to avoid browser password prompts`
		);
	}
});
