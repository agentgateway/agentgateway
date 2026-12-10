import { Input } from 'antd';

import { EnumSelector } from '@/components/EnumSelector';
import { Field } from '@/components/Primitives';
import {
	type AuthorizationLocationDraft,
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import {
	type SecretDraft,
	SecretField,
	secretFrom,
	secretToValue
} from '@/policies/backendAuth/common';
import { ListEditor } from '@/policies/ListEditor';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

const algorithms = ['RS256', 'RS384', 'RS512', 'PS256', 'ES256', 'ES384'] as const;

export type JwtSignDraft = {
	signingKey: SecretDraft;
	alg: (typeof algorithms)[number];
	kid: string;
	ttl: string;
	claims: Record<string, string>;
	claimExpressions: Record<string, string>;
	requiredClaims: string[];
	location: AuthorizationLocationDraft;
};

const str = (value: unknown) => (typeof value === 'string' ? value : '');

export function jwtSignDraftFrom(value: unknown): JwtSignDraft {
	const jwt = isRecord(value) ? value : {};
	const claims = isRecord(jwt.claims) ? jwt.claims : {};
	const expressions = isRecord(jwt.claimExpressions) ? jwt.claimExpressions : {};
	return {
		signingKey: secretFrom(jwt.signingKey),
		alg: algorithms.find(alg => alg === jwt.alg) ?? 'RS256',
		kid: str(jwt.kid),
		ttl: str(jwt.ttl),
		claims: Object.fromEntries(Object.entries(claims).map(([key, v]) => [key, claimText(v)])),
		claimExpressions: Object.fromEntries(
			Object.entries(expressions).map(([key, v]) => [key, str(v)])
		),
		requiredClaims: Array.isArray(jwt.requiredClaims) ? jwt.requiredClaims.map(str) : [],
		location: authorizationLocationFrom(jwt.location)
	};
}

export function jwtSignDraftToValue(draft: JwtSignDraft): unknown {
	const value = (cleanEmpty({
		signingKey: secretToValue(draft.signingKey),
		alg: draft.alg,
		kid: draft.kid.trim(),
		ttl: draft.ttl.trim(),
		claimExpressions: draft.claimExpressions,
		requiredClaims: draft.requiredClaims,
		location: authorizationLocationToValue(draft.location)
	}) ?? {}) as Record<string, unknown>;
	// Claim values are arbitrary JSON, where empty values are meaningful.
	const claims = Object.entries(draft.claims).map(([key, text]) => [key, claimValue(text)]);
	return claims.length ? { ...value, claims: Object.fromEntries(claims) } : value;
}

// Claim values are JSON; text that is not JSON is a string. A string that
// would read as JSON is shown quoted so it stays a string.
function claimText(value: unknown): string {
	if (typeof value !== 'string') return JSON.stringify(value);
	return claimValue(value) === value ? value : JSON.stringify(value);
}

function claimValue(text: string): unknown {
	try {
		return JSON.parse(text);
	} catch {
		return text;
	}
}

export function JwtSignFields(props: {
	value: JwtSignDraft;
	help: SchemaHelp;
	onChange: (next: JwtSignDraft) => void;
}) {
	const draft = props.value;
	const patch = (next: Partial<JwtSignDraft>) => props.onChange({ ...draft, ...next });
	const tip = (path: string) => props.help.field('JwtSignAuth', path);
	return (
		<>
			<SecretField
				label="Signing key"
				path="jwtSign.signingKey"
				tooltip={tip('signingKey')}
				value={draft.signingKey}
				onChange={signingKey => patch({ signingKey })}
				placeholder={'-----BEGIN PRIVATE KEY-----\n...'}
				filePlaceholder="/etc/agentgateway/jwt-signing.pem"
				multiline
				missing={!secretToValue(draft.signingKey)}
			/>
			<div className="form-grid">
				<Field label="Algorithm" path="jwtSign.alg" tooltip={tip('alg')}>
					<EnumSelector
						ariaLabel="Algorithm"
						value={draft.alg}
						options={algorithms.map(alg => ({ value: alg, label: alg }))}
						onChange={alg => patch({ alg })}
					/>
				</Field>
				<Field label="Key ID" path="jwtSign.kid" tooltip={tip('kid')}>
					<Input value={draft.kid} onChange={event => patch({ kid: event.target.value })} />
				</Field>
				<Field label="Lifetime" path="jwtSign.ttl" tooltip={tip('ttl')}>
					<Input
						value={draft.ttl}
						onChange={event => patch({ ttl: event.target.value })}
						placeholder="300s"
					/>
				</Field>
			</div>
			<KeyValueEditor
				label="Claims"
				tooltip={tip('claims')}
				values={draft.claims}
				keyPlaceholder="iss"
				valuePlaceholder={'text, or JSON such as 42 or ["a", "b"]'}
				quickKeys={['iss', 'sub', 'aud']}
				onChange={claims => patch({ claims })}
			/>
			<KeyValueEditor
				label="Claims from CEL"
				tooltip={tip('claimExpressions')}
				values={draft.claimExpressions}
				keyPlaceholder="sub"
				valuePlaceholder="jwt.sub"
				valueKind="cel"
				onChange={claimExpressions => patch({ claimExpressions })}
			/>
			<ListEditor
				label="Required claims"
				tooltip={tip('requiredClaims')}
				values={draft.requiredClaims}
				placeholder="sub"
				onChange={requiredClaims => patch({ requiredClaims })}
			/>
			<CredentialLocationSetting
				value={draft.location}
				help={props.help}
				defaultDescription="Default: Authorization: Bearer <token>"
				description="Override where the signed token is sent."
				allowExpression={false}
				onChange={location => patch({ location })}
			/>
		</>
	);
}
