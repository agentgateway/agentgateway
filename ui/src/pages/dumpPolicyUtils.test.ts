import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
	emptyPolicyFilters,
	filterPolicies,
	hasPolicyFilters,
	policyFilterOptions,
	type TargetedPolicy
} from '#pages/dumpPolicyUtils.ts';

const policies: TargetedPolicy[] = [
	{
		key: 'traffic/team-a/jwt',
		name: { kind: 'AgentgatewayPolicy', namespace: 'team-a', name: 'jwt' },
		target: { gateway: { gatewayName: 'edge', gatewayNamespace: 'infra', listenerName: null } },
		policy: { traffic: { jwtAuth: {} } }
	},
	{
		key: 'traffic/team-b/cors',
		name: { kind: 'AgentgatewayPolicy', namespace: 'team-b', name: 'cors' },
		target: { route: { name: 'checkout', namespace: 'team-b', kind: 'HTTPRoute' } },
		policy: { traffic: { cors: {} } }
	},
	{
		key: 'backend/team-a/auth',
		name: { kind: 'AgentgatewayPolicy', namespace: 'team-a', name: 'auth' },
		target: { backend: { backend: { name: 'openai', namespace: 'team-a' } } },
		policy: { backend: { backendAuth: {} } }
	},
	{ key: 'unnamed', target: { other: {} } }
];

const keys = (list: TargetedPolicy[]) => list.map(policy => policy.key);

test('lists the filter values found in the dump', () => {
	assert.deepEqual(policyFilterOptions(policies), {
		namespaces: ['team-a', 'team-b'],
		types: ['backendAuth', 'cors', 'jwtAuth', 'policy'],
		targetKinds: ['Backend', 'Gateway', 'Other', 'Route']
	});
});

test('keeps every policy when no filter is set', () => {
	assert.equal(hasPolicyFilters(emptyPolicyFilters), false);
	assert.deepEqual(keys(filterPolicies(policies, emptyPolicyFilters)), keys(policies));
	assert.equal(hasPolicyFilters({ ...emptyPolicyFilters, search: '   ' }), false);
});

test('filters by namespace, type and target', () => {
	assert.deepEqual(
		keys(filterPolicies(policies, { ...emptyPolicyFilters, namespaces: ['team-a'] })),
		['traffic/team-a/jwt', 'backend/team-a/auth']
	);
	assert.deepEqual(keys(filterPolicies(policies, { ...emptyPolicyFilters, types: ['cors'] })), [
		'traffic/team-b/cors'
	]);
	assert.deepEqual(
		keys(filterPolicies(policies, { ...emptyPolicyFilters, targetKinds: ['Backend', 'Route'] })),
		['traffic/team-b/cors', 'backend/team-a/auth']
	);
});

test('combines filters so a policy has to pass all of them', () => {
	assert.deepEqual(
		keys(
			filterPolicies(policies, {
				...emptyPolicyFilters,
				namespaces: ['team-a'],
				targetKinds: ['Gateway']
			})
		),
		['traffic/team-a/jwt']
	);
});

test('searches names, types and targets ignoring case', () => {
	const search = (text: string) =>
		keys(filterPolicies(policies, { ...emptyPolicyFilters, search: text }));
	assert.deepEqual(search('TEAM-B/cors'), ['traffic/team-b/cors']);
	assert.deepEqual(search('jwtauth'), ['traffic/team-a/jwt']);
	assert.deepEqual(search('checkout'), ['traffic/team-b/cors']);
	assert.deepEqual(search('  openai '), ['backend/team-a/auth']);
	assert.deepEqual(search('missing'), []);
});
