import { Input, InputNumber } from 'antd';

import { Field } from '@/components/Primitives';
import { AuthList, authListValues } from '@/policies/AuthenticationFields';
import {
	type AuthorizationLocationDraft,
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import { AuthPairs, AuthSteps, authPairs } from '@/policies/backendAuth/AuthFields';
import {
	type SigningKeyDraft,
	SigningKeyFields,
	signingKeyFrom,
	signingKeyToValue
} from '@/policies/backendAuth/SigningKeyFields';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { TransformationRow } from '@/policies/TransformationFields';
import type { SchemaHelp } from '@/schemaHelp';

export type JwtSignDraft = SigningKeyDraft & {
	ttl: string;
	claims: TransformationRow[];
	claimExpressions: TransformationRow[];
	requiredClaims: string[];
	location: AuthorizationLocationDraft;
	// null when caching is off.
	cacheEntries: number | null;
};

const defaultCacheEntries = 1024;

const str = (value: unknown) => (typeof value === 'string' ? value : '');

export function jwtSignDraftFrom(value: unknown): JwtSignDraft {
	const jwt = isRecord(value) ? value : {};
	const claims = isRecord(jwt.claims) ? jwt.claims : {};
	const expressions = isRecord(jwt.claimExpressions) ? jwt.claimExpressions : {};
	return {
		...signingKeyFrom(jwt),
		ttl: str(jwt.ttl),
		claims: Object.entries(claims).map(([key, v]) => [key, claimText(v)]),
		claimExpressions: Object.entries(expressions).map(([key, v]) => [key, str(v)]),
		requiredClaims: Array.isArray(jwt.requiredClaims) ? jwt.requiredClaims.map(str) : [],
		location: authorizationLocationFrom(jwt.location),
		cacheEntries: cacheEntriesFrom(jwt.cache)
	};
}

function cacheEntriesFrom(cache: unknown): number | null {
	if (!isRecord(cache)) return null;
	return typeof cache.maxEntries === 'number' ? cache.maxEntries : defaultCacheEntries;
}

export function jwtSignDraftToValue(draft: JwtSignDraft): unknown {
	const value = (cleanEmpty({
		...signingKeyToValue(draft),
		ttl: draft.ttl.trim(),
		claimExpressions: Object.fromEntries(authPairs(draft.claimExpressions)),
		requiredClaims: authListValues(draft.requiredClaims),
		location: authorizationLocationToValue(draft.location),
		cache: draft.cacheEntries === null ? undefined : { maxEntries: draft.cacheEntries }
	}) ?? {}) as Record<string, unknown>;
	// Claim values are arbitrary JSON, where empty values are meaningful.
	const claims = authPairs(draft.claims).map(([key, text]) => [key, claimValue(text)]);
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
		<AuthSteps
			steps={[
				{
					title: 'Signing key',
					summary: draft.alg,
					content: (
						<SigningKeyFields
							value={draft}
							at="jwtSign"
							tip={tip}
							filePlaceholder="/etc/agentgateway/jwt-signing.pem"
							showAdvanced={Boolean(
								draft.ttl || draft.location.mode !== 'default' || draft.cacheEntries !== null
							)}
							onChange={patch}
						>
							<Field label="Lifetime" path="jwtSign.ttl" tooltip={tip('ttl')}>
								<Input
									value={draft.ttl}
									onChange={event => patch({ ttl: event.target.value })}
									placeholder="300s"
								/>
							</Field>
							<Field
								label="Token cache entries"
								path="jwtSign.cache.maxEntries"
								tooltip={tip('cache')}
							>
								<InputNumber
									min={0}
									precision={0}
									value={draft.cacheEntries}
									onChange={cacheEntries => patch({ cacheEntries })}
									placeholder="Off"
								/>
							</Field>

							<CredentialLocationSetting
								value={draft.location}
								help={props.help}
								defaultDescription="Default: Authorization: Bearer <token>"
								description="Override where the signed token is sent."
								allowExpression={false}
								onChange={location => patch({ location })}
							/>
						</SigningKeyFields>
					)
				},
				{
					title: 'Claims',
					content: (
						<>
							<AuthPairs
								label="Claims"
								noun="claim"
								plain
								suggestions={['iss', 'sub', 'aud']}
								hint="Enter text or JSON."
								tooltip={tip('claims')}
								value={draft.claims}
								onChange={claims => patch({ claims })}
							/>
							<AuthPairs
								label="Claims from CEL"
								noun="claim"
								tooltip={tip('claimExpressions')}
								value={draft.claimExpressions}
								onChange={claimExpressions => patch({ claimExpressions })}
							/>
							<AuthList
								label="Required claims"
								noun="claim"
								tooltip={tip('requiredClaims')}
								values={draft.requiredClaims}
								placeholder="sub"
								onChange={requiredClaims => patch({ requiredClaims })}
							/>
						</>
					)
				}
			]}
		/>
	);
}
