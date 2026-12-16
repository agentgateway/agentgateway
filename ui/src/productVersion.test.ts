import assert from 'node:assert/strict';
import { test } from 'node:test';

import { productVersion } from '#productVersion.ts';

const COMMIT = 'dffe42ab7be6017813aa34d1e4c801f18e0835e2';

test('shows only the release version, dropping the commit', () => {
	assert.deepEqual(productVersion('1.8.1', COMMIT), {
		value: '1.8.1',
		label: 'Version 1.8.1',
		localBuild: false,
		tag: '1.8.1',
		commit: '',
		releaseNotesUrl: 'https://github.com/agentgateway/agentgateway/releases/tag/v1.8.1',
		logLine: 'Version 1.8.1'
	});
});

test('strips one leading v before a digit and links with exactly one', () => {
	assert.equal(productVersion('v1.9.0-rc.1', '')?.value, '1.9.0-rc.1');
	assert.equal(
		productVersion('V1.9.0-rc.1', '')?.releaseNotesUrl,
		'https://github.com/agentgateway/agentgateway/releases/tag/v1.9.0-rc.1'
	);
	assert.equal(productVersion('vendor', '')?.value, 'vendor');
});

test('shows the short commit on a local build, with the full one for the tooltip', () => {
	assert.deepEqual(productVersion('', COMMIT), {
		value: 'dffe42a',
		label: `Version ${COMMIT} (local build)`,
		localBuild: true,
		tag: '',
		commit: COMMIT,
		releaseNotesUrl: '',
		logLine: `Version dffe42a (local build), commit ${COMMIT}`
	});
});

for (const version of [
	'v1.8.1-dirty',
	'v1.8.1-12-gabc1234-dirty',
	'v1.8.1-12-gabc1234',
	'abc1234',
	'abc1234-dirty',
	`${COMMIT}-dirty`,
	'unknown',
	'UNKNOWN',
	'dev',
	' ',
	'0.0.0',
	'v0.0.0-abc1234'
]) {
	test(`treats ${JSON.stringify(version)} as a local build`, () => {
		const result = productVersion(version, `${COMMIT}-dirty`);
		assert.equal(result?.localBuild, true);
		assert.equal(result?.commit, COMMIT);
		assert.equal(result?.value, 'dffe42a');
		assert.equal(result?.releaseNotesUrl, '');
	});
}

test('takes the hash from the version when the commit is unknown', () => {
	assert.equal(productVersion('v1.8.1-12-gabc1234-dirty', 'unknown')?.commit, 'abc1234');
	assert.equal(productVersion('abc1234ef', '')?.value, 'abc1234');
	assert.equal(productVersion(`${COMMIT}-dirty`, `${COMMIT}-dirty`)?.commit, COMMIT);
});

test('never links release notes for a dirty version with no hash', () => {
	const result = productVersion('v1.8.1-dirty', 'unknown');
	assert.equal(result?.releaseNotesUrl, '');
	assert.equal(result?.localBuild, false);
});

test('shows a nightly as a version, with no commit or release notes', () => {
	assert.deepEqual(productVersion('v0.0.0-alpha.g0123456789ab', COMMIT), {
		value: '0.0.0-alpha.g0123456789ab',
		label: 'Version 0.0.0-alpha.g0123456789ab',
		localBuild: false,
		tag: '0.0.0-alpha.g0123456789ab',
		commit: '',
		releaseNotesUrl: '',
		logLine: 'Version 0.0.0-alpha.g0123456789ab'
	});
});

test('shows a local-looking version as given when no hash is known', () => {
	const result = productVersion('0.0.0', '');
	assert.equal(result?.value, '0.0.0');
	assert.equal(result?.localBuild, false);
	assert.equal(result?.releaseNotesUrl, '');
});

test('does not treat short hex or prereleases as local builds', () => {
	for (const version of ['abc123', '1.0.0-beta-2', '0.0.10', '2026.11.1-patch.0']) {
		assert.equal(productVersion(version, COMMIT)?.localBuild, false, version);
	}
});

test('returns null when neither version nor commit is known', () => {
	assert.equal(productVersion('', ''), null);
	assert.equal(productVersion('unknown', 'unknown'), null);
	assert.equal(productVersion('dev', ' -dirty'), null);
	assert.equal(
		productVersion(undefined as unknown as string, undefined as unknown as string),
		null
	);
});
