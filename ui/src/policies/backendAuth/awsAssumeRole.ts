import type { AwsAssumeRole } from '@/gateway-config';

export type SessionNameMode = 'auto' | 'fixed' | 'cel';

export type AssumeRoleDraft = {
	roleArn: string;
	sessionMode: SessionNameMode;
	sessionName: string;
	externalId: string;
	staticTags: [string, string][];
	celTags: [string, string][];
};

// The one rule worth checking in the form; the gateway validates everything else on save.
export const roleArnPattern = /^arn:aws[a-z-]*:iam::\d{12}:role\/.+$/;

export function emptyAssumeRoleDraft(): AssumeRoleDraft {
	return {
		roleArn: '',
		sessionMode: 'auto',
		sessionName: '',
		externalId: '',
		staticTags: [],
		celTags: []
	};
}

export function assumeRoleDraftFrom(value: AwsAssumeRole): AssumeRoleDraft {
	const session = value.sessionName;
	const staticTags: [string, string][] = [];
	const celTags: [string, string][] = [];
	for (const tag of value.tags ?? []) {
		if (tag.expression != null) celTags.push([tag.key, tag.expression]);
		else staticTags.push([tag.key, tag.value ?? '']);
	}
	return {
		roleArn: value.roleArn ?? '',
		sessionMode: session == null ? 'auto' : typeof session === 'string' ? 'fixed' : 'cel',
		sessionName: session == null ? '' : typeof session === 'string' ? session : session.expression,
		externalId: value.externalId ?? '',
		staticTags,
		celTags
	};
}

export function assumeRoleDraftToValue(draft: AssumeRoleDraft): AwsAssumeRole {
	const sessionName = draft.sessionName.trim();
	const externalId = draft.externalId.trim();
	const tags = [
		...draft.staticTags
			.filter(([key]) => key.trim())
			.map(([key, value]) => ({ key: key.trim(), value })),
		...draft.celTags
			.filter(([key]) => key.trim())
			.map(([key, expression]) => ({ key: key.trim(), expression }))
	];
	const value: AwsAssumeRole = { roleArn: draft.roleArn.trim() };
	if (sessionName && draft.sessionMode === 'fixed') value.sessionName = sessionName;
	if (sessionName && draft.sessionMode === 'cel') value.sessionName = { expression: sessionName };
	if (externalId) value.externalId = externalId;
	if (tags.length) value.tags = tags;
	return value;
}

// The role's name, for list summaries: `arn:aws:iam::123:role/team/bedrock` -> `bedrock`.
export function roleName(roleArn: string): string {
	return roleArn.split('/').pop() || roleArn;
}

// Summary for AWS auth the model form can edit; null for anything else, which stays "custom".
export function awsCredentialSummary(auth: unknown): string | null {
	if (typeof auth !== 'object' || auth === null) return null;
	const keys = Object.keys(auth);
	if (keys.length !== 1 || keys[0] !== 'aws') return null;
	const aws = (auth as { aws: unknown }).aws;
	if (typeof aws !== 'object' || aws === null) return null;
	if ('accessKeyId' in aws) return 'Static AWS keys';
	const role = (aws as { assumeRole?: { roleArn?: string } | null }).assumeRole;
	return role?.roleArn ? `Assumes role ${roleName(role.roleArn)}` : 'Ambient AWS';
}
