import assert from 'node:assert/strict';
import { test } from 'node:test';

import { setEmailTokenization } from '#pages/models/emailTokenization.ts';

test('clearing email override preserves other guards without mutating the original', () => {
	const request = [{ regex: { action: 'audit' as const, rules: [{ builtin: 'email' as const }] } }];
	const original = { request, streaming: 'Enabled' as const, tokenization: { email: false } };
	const before = structuredClone(original);
	assert.deepEqual(setEmailTokenization(original, undefined), { request, streaming: 'Enabled' });
	assert.deepEqual(original, before);
});

test('an explicit false survives while inheritance removes empty policy containers', () => {
	assert.deepEqual(setEmailTokenization(undefined, false), { tokenization: { email: false } });
	assert.deepEqual(setEmailTokenization({ tokenization: { email: true } }, false), {
		tokenization: { email: false }
	});
	assert.equal(setEmailTokenization({ tokenization: { email: false } }, undefined), undefined);
	assert.equal(setEmailTokenization(undefined, undefined), undefined);
});
