import assert from 'node:assert/strict';
import { test } from 'node:test';

import { productVersion } from '#productVersion.ts';

const COMMIT = 'dffe42ab7be6017813aa34d1e4c801f18e0835e2';

test('shows a release version without its v and links its release notes', () => {
	assert.deepEqual(productVersion('v1.8.1', COMMIT), {
		value: '1.8.1',
		tag: '1.8.1',
		commit: '',
		releaseNotesUrl: 'https://github.com/agentgateway/agentgateway/releases/tag/v1.8.1',
		logLine: 'Version 1.8.1'
	});
});

test('shows the short commit on a local build, keeping the full one', () => {
	assert.deepEqual(productVersion('', COMMIT), {
		value: 'dffe42a',
		tag: '',
		commit: COMMIT,
		releaseNotesUrl: '',
		logLine: `Version dffe42a (local build), commit ${COMMIT}`
	});
});

test('treats describe output, bare hashes, placeholders and -dirty as local builds', () => {
	for (const version of [
		'unknown',
		'v1.8.1-12-gabc1234-dirty',
		'abc1234',
		'0.0.0',
		'v1.8.1-dirty'
	]) {
		const result = productVersion(version, `${COMMIT}-dirty`);
		assert.equal(result?.commit, COMMIT, version);
		assert.equal(result?.value, 'dffe42a', version);
	}
	assert.equal(productVersion('v1.8.1-12-gabc1234', 'unknown')?.commit, 'abc1234');
});

test('shows a nightly as a version with no release notes', () => {
	const result = productVersion('v0.0.0-alpha.g0123456789ab', COMMIT);
	assert.equal(result?.tag, '0.0.0-alpha.g0123456789ab');
	assert.equal(result?.releaseNotesUrl, '');
});

test('does not mistake versions without a hash for local builds', () => {
	assert.equal(productVersion('0.0.0', '')?.tag, '0.0.0');
	assert.equal(productVersion('0.0.0', '')?.releaseNotesUrl, '');
	for (const version of ['abc123', '1.0.0-beta-2', '2026.11.1-patch.0']) {
		assert.equal(productVersion(version, COMMIT)?.tag, version);
	}
});

test('returns null when neither version nor commit is known', () => {
	assert.equal(productVersion('unknown', 'unknown'), null);
	assert.equal(productVersion('', ' -dirty'), null);
});
