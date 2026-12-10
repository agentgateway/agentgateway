import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
	assumeRoleDraftFrom,
	assumeRoleDraftToValue,
	awsCredentialSummary,
	roleArnPattern,
	roleName
} from '#policies/backendAuth/awsAssumeRole.ts';

const role = {
	roleArn: 'arn:aws:iam::123456789012:role/bedrock',
	sessionName: { expression: 'jwt.sub' },
	externalId: 'partner-42',
	tags: [
		{ key: 'team', value: 'platform' },
		{ key: 'user', expression: 'jwt.sub' }
	]
};

test('a role loaded from config saves back unchanged', () => {
	assert.deepEqual(assumeRoleDraftToValue(assumeRoleDraftFrom(role)), role);
});

test('editing the ARN keeps session name, external ID, and tags', () => {
	const draft = assumeRoleDraftFrom(role);
	draft.roleArn = 'arn:aws:iam::123456789012:role/other';
	assert.deepEqual(assumeRoleDraftToValue(draft), {
		...role,
		roleArn: 'arn:aws:iam::123456789012:role/other'
	});
});

test('a fixed session name stays a plain string', () => {
	const value = { roleArn: role.roleArn, sessionName: 'agentgateway' };
	assert.deepEqual(assumeRoleDraftToValue(assumeRoleDraftFrom(value)), value);
});

test('ARN check accepts partitions and paths', () => {
	assert.ok(roleArnPattern.test('arn:aws-us-gov:iam::123456789012:role/team/bedrock'));
	assert.ok(!roleArnPattern.test('arn:aws:iam::1234:role/bedrock'));
	assert.ok(!roleArnPattern.test('bedrock'));
});

test('list summary shows the role name', () => {
	assert.equal(roleName('arn:aws:iam::123456789012:role/team/bedrock'), 'bedrock');
});

test('list summary for AWS auth the form can edit', () => {
	assert.equal(awsCredentialSummary({ aws: { assumeRole: role } }), 'Assumes role bedrock');
	assert.equal(awsCredentialSummary({ aws: { region: 'us-east-1' } }), 'Ambient AWS');
	assert.equal(
		awsCredentialSummary({ aws: { accessKeyId: 'a', secretAccessKey: 'b' } }),
		'Static AWS keys'
	);
	// Extra credentials aren't editable in the form, so this stays "custom".
	assert.equal(awsCredentialSummary({ aws: {}, credentials: [] }), null);
});
