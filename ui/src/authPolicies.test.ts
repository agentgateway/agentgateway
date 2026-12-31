import assert from 'node:assert/strict';
import { test } from 'node:test';

import { authPolicyWarning } from '#authPolicies.ts';

const gateway = { name: 'public', policies: { apiKey: { mode: 'permissive' } } };

test('describes only requests whose credentials the gateway verifies', () => {
	const strict = authPolicyWarning('apiKey', { mode: 'strict' }, [gateway]);
	assert.ok(strict);
	assert.match(strict.title, /API key/);
	assert.match(strict.message, /may reject/);
	assert.match(strict.message, /Require authentication before removing/);
	const optional = authPolicyWarning('apiKey', {}, [gateway]);
	assert.ok(optional);
	assert.match(optional.message, /skips the check/);
});

test('matches header names case-insensitively regardless of prefix', () => {
	const custom = {
		name: 'custom',
		policies: { apiKey: { location: { header: { name: 'X-Api-Key', prefix: 'Key ' } } } }
	};
	const overlap = authPolicyWarning('apiKey', { location: { header: { name: 'x-api-key' } } }, [
		gateway,
		custom,
		{ name: 'missing', policies: undefined }
	]);
	assert.ok(overlap);
	assert.match(overlap.message, /^Gateway custom removes/);
});

test('cookie and query parameter names are case sensitive and scoped by type', () => {
	for (const kind of ['cookie', 'queryParameter']) {
		const apiKey = { location: { [kind]: { name: 'token' } } };
		const gateways = [{ name: 'public', policies: { apiKey } }];
		assert.ok(authPolicyWarning('apiKey', apiKey, gateways));
		for (const location of [
			{ [kind]: { name: 'Token' } },
			{ header: { name: 'token' } },
			{ expression: 'request.headers["token"]' }
		]) {
			assert.equal(authPolicyWarning('apiKey', { location }, gateways), undefined);
		}
	}
});

test('skips expressions, missing policies, different methods and requireAuthentication', () => {
	const expression = { location: { expression: 'request.headers["authorization"]' } };
	assert.equal(
		authPolicyWarning('apiKey', {}, [{ name: 'public', policies: { apiKey: expression } }]),
		undefined
	);
	assert.equal(authPolicyWarning('apiKey', null, [gateway]), undefined);
	assert.equal(authPolicyWarning('apiKey', expression, [gateway]), undefined);
	assert.equal(authPolicyWarning('jwtAuth', {}, [gateway]), undefined);
	assert.equal(authPolicyWarning('requireAuthentication', ['apiKey'], [gateway]), undefined);
});

test('basic auth respects authorizationLocation and avoids assuming a 401 response', () => {
	const authorizationLocation = { header: { name: 'Proxy-Authorization' } };
	const gateways = [{ name: 'proxy', policies: { basicAuth: { authorizationLocation } } }];
	assert.equal(authPolicyWarning('basicAuth', {}, gateways), undefined);
	const basic = authPolicyWarning('basicAuth', { mode: 'strict', authorizationLocation }, gateways);
	assert.ok(basic);
	assert.match(basic.message, /may reject/);
	assert.doesNotMatch(basic.message, /401/);
});

test('suggests preserving JWTs only on gateways that remove the token', () => {
	const gateways = [
		{ name: 'public', policies: { jwtAuth: { mode: 'permissive' } } },
		{ name: 'private', policies: { jwtAuth: { preserveToken: true } } }
	];
	const warning = authPolicyWarning('jwtAuth', { audiences: ['llm'] }, gateways);
	assert.ok(warning);
	assert.match(warning.message, /^Gateway public removes/);
	assert.match(warning.message, /preserveToken/);
	assert.doesNotMatch(warning.message, /Require authentication|removing/);
});
