import assert from 'node:assert/strict';
import { test } from 'node:test';

import { llmRequiresCredential as requiresCredential } from '#llmCredentialPolicy.ts';
import type { LlmPolicy } from '#types.ts';

const optionalApiKey = { apiKey: { mode: 'optional' } };

// Policies are trimmed to the fields the check reads.
const llmRequiresCredential = (policies?: object) => requiresCredential(policies as LlmPolicy);

test('optional API keys alone do not require a credential', () => {
	assert.equal(llmRequiresCredential(undefined), false);
	assert.equal(llmRequiresCredential(optionalApiKey), false);
	assert.equal(llmRequiresCredential({ ...optionalApiKey, jwtAuth: { mode: 'optional' } }), false);
});

test('allow rules that all need an identity require a credential', () => {
	assert.equal(
		llmRequiresCredential({
			...optionalApiKey,
			jwtAuth: { mode: 'optional' },
			authorization: {
				rules: [{ allow: 'jwt.groups.exists(g, g == "eng")' }, { allow: 'has(apiKey.key)' }]
			}
		}),
		true
	);
});

test('plain string rules are allow rules', () => {
	assert.equal(
		llmRequiresCredential({ ...optionalApiKey, authorization: { rules: ['has(apiKey.key)'] } }),
		true
	);
	assert.equal(
		llmRequiresCredential({
			...optionalApiKey,
			authorization: { rules: ['has(apiKey.key)', 'true'] }
		}),
		false
	);
});

test('an allow rule without an identity keeps anonymous access open', () => {
	assert.equal(
		llmRequiresCredential({
			...optionalApiKey,
			authorization: { rules: [{ allow: 'has(jwt.sub)' }, { allow: 'true' }] }
		}),
		false
	);
});

test('rules that can pass without an identity keep anonymous access open', () => {
	for (const allow of [
		'!has(jwt.sub)',
		'has(jwt.sub) ? true : true',
		'has(jwt.sub) || true',
		'has(jwt.sub) == false',
		'has(apiKey.key) != true',
		'false == has(jwt.sub)',
		'request.path == "/jwt.example"',
		"request.path == '/apiKey.example'"
	]) {
		assert.equal(
			llmRequiresCredential({ ...optionalApiKey, authorization: { rules: [{ allow }] } }),
			false,
			allow
		);
	}
});

test('rules whose every alternative needs an identity require a credential', () => {
	for (const allow of ['jwt.team == "eng" || has(apiKey.key)', 'jwt.sub != "blocked"']) {
		assert.equal(
			llmRequiresCredential({ ...optionalApiKey, authorization: { rules: [{ allow }] } }),
			true,
			allow
		);
	}
});

test('a require rule that needs an identity requires a credential', () => {
	assert.equal(
		llmRequiresCredential({
			...optionalApiKey,
			authorization: {
				rules: [{ allow: 'true' }, { require: 'basicAuth.username == "ci"' }]
			}
		}),
		true
	);
});

test('deny rules do not require a credential', () => {
	assert.equal(
		llmRequiresCredential({
			...optionalApiKey,
			authorization: { rules: [{ deny: 'jwt.sub == "blocked"' }] }
		}),
		false
	);
});

test('strict authentication policies require a credential', () => {
	assert.equal(llmRequiresCredential({ ...optionalApiKey, jwtAuth: { mode: 'strict' } }), true);
	assert.equal(llmRequiresCredential({ ...optionalApiKey, basicAuth: { mode: 'strict' } }), true);
});

test('external authorization requires a credential', () => {
	assert.equal(llmRequiresCredential({ ...optionalApiKey, extAuthz: { backend: 'authz' } }), true);
});

test('external authorization that fails open keeps anonymous access open', () => {
	const extAuthz = { backend: 'authz', failureMode: 'allow' };
	assert.equal(llmRequiresCredential({ ...optionalApiKey, extAuthz }), false);
	assert.equal(
		llmRequiresCredential({
			...optionalApiKey,
			extAuthz: {
				conditional: [
					{ condition: 'request.path.startsWith("/v1")', ...extAuthz },
					{ backend: 'authz' }
				]
			}
		}),
		false
	);
	assert.equal(
		llmRequiresCredential({
			...optionalApiKey,
			extAuthz: { backend: 'authz', failureMode: 'deny' }
		}),
		true
	);
});

test('conditional external authorization requires a credential only with a fallback', () => {
	const conditional = [{ condition: 'request.path.startsWith("/v1")', backend: 'authz' }];
	assert.equal(llmRequiresCredential({ ...optionalApiKey, extAuthz: { conditional } }), false);
	assert.equal(
		llmRequiresCredential({
			...optionalApiKey,
			extAuthz: { conditional: [...conditional, { backend: 'authz' }] }
		}),
		true
	);
});

test('OIDC requires a credential unless it is permissive', () => {
	const oidc = { issuer: 'https://idp.example.com' };
	assert.equal(llmRequiresCredential({ ...optionalApiKey, oidc }), true);
	assert.equal(
		llmRequiresCredential({ ...optionalApiKey, oidc: { ...oidc, credentials: 'permissive' } }),
		false
	);
});
