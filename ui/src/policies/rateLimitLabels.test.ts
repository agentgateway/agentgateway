import assert from 'node:assert/strict';
import { test } from 'node:test';

import { rateLimitFieldLabels } from '#policies/rateLimitLabels.ts';

test('request limits use request wording', () => {
	const labels = rateLimitFieldLabels('requests');
	assert.equal(labels.max, 'Max requests (burst)');
	assert.equal(labels.perFill, 'Requests per fill');
	assert.doesNotMatch(`${labels.maxHelp} ${labels.perFillHelp}`, /token/i);
});

test('token limits keep token wording', () => {
	const labels = rateLimitFieldLabels('tokens');
	assert.equal(labels.max, 'Max tokens (burst)');
	assert.equal(labels.perFill, 'Tokens per fill');
});
