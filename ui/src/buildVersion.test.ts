import assert from 'node:assert/strict';
import { test } from 'node:test';

import { buildVersionLabel } from '#buildVersion.ts';

test('keeps a release version as is', () => {
	assert.equal(buildVersionLabel('v1.8.2'), 'v1.8.2');
	assert.equal(buildVersionLabel('1.9.0-rc.1'), '1.9.0-rc.1');
	assert.equal(buildVersionLabel('unknown'), 'unknown');
});

test('shortens a commit hash to 7 characters', () => {
	assert.equal(buildVersionLabel('dffe42ab7be6017813aa34d1e4c801f18e0835e2'), 'dffe42a');
});

test('keeps the dirty marker on a short hash', () => {
	assert.equal(
		buildVersionLabel('dffe42ab7be6017813aa34d1e4c801f18e0835e2-dirty'),
		'dffe42a-dirty'
	);
});

test('does not shorten short hex release names', () => {
	assert.equal(buildVersionLabel('abc123'), 'abc123');
});
