import { Input, InputNumber } from 'antd';
import { SlidersHorizontal } from 'lucide-react';

import { EnumSelector } from '@/components/EnumSelector';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import { TrafficPolicySection } from '@/pages/traffic/TrafficPolicySection';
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
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';
import { isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

const str = (value: unknown) => (typeof value === 'string' ? value : '');

// -- Token endpoint: one URL, path included --

export type EndpointDraft = {
	url: string;
	// The URL as opened, and the separate `path` it was opened with, kept while the URL is unchanged.
	initialUrl: string;
	initialPath: string;
	policies: Record<string, unknown> | null;
};

// The form edits a token endpoint given as a URL; a service or backend reference opens as YAML.
export function endpointFits(value: unknown) {
	return !isRecord(value) || !('service' in value || 'backend' in value);
}

export function endpointDraftFrom(value: Record<string, unknown>): EndpointDraft {
	const host = str(value.host);
	const path = str(value.path);
	const url = path ? `${host.replace(/\/+$/, '')}/${path.replace(/^\/+/, '')}` : host;
	return {
		url,
		initialUrl: url,
		initialPath: path,
		policies: isRecord(value.policies) ? value.policies : null
	};
}

export function endpointDraftToValue(draft: EndpointDraft) {
	const url = draft.url.trim();
	return {
		host: url,
		path: url === draft.initialUrl ? draft.initialPath || undefined : undefined,
		policies: draft.policies ?? undefined
	};
}

export function EndpointFields(props: {
	value: EndpointDraft;
	help: SchemaHelp;
	// The path prefix this endpoint has in the policy, such as `oauthTokenExchange`.
	at: string;
	onChange: (next: EndpointDraft) => void;
}) {
	const draft = props.value;
	const patch = (next: Partial<EndpointDraft>) => props.onChange({ ...draft, ...next });
	return (
		<>
			<Field
				label="Token endpoint URL"
				path={`${props.at}.host`}
				missing={!draft.url.trim()}
				tooltip="The full URL of the token endpoint, including its path."
			>
				<Input
					value={draft.url}
					onChange={event => patch({ url: event.target.value })}
					placeholder="https://idp.example.com/oauth2/token"
				/>
			</Field>
			<TrafficPolicySection
				title="Token endpoint policies"
				schemaRoot="SimpleLocalBackendPolicies"
				policies={draft.policies}
				onChange={policies => patch({ policies })}
			/>
		</>
	);
}

// -- Client authentication at the token endpoint --

type ClientAuthMethod = 'none' | 'clientSecretBasic' | 'clientSecretPost' | 'privateKeyJwt';
const signingAlgs = ['RS256', 'RS384', 'RS512', 'PS256', 'ES256', 'ES384'] as const;

export type ClientAuthDraft = PrivateKeyJwtDraft & {
	method: ClientAuthMethod;
	clientId: string;
	clientSecret: SecretDraft;
};

export type PrivateKeyJwtDraft = {
	signingKey: SecretDraft;
	alg: (typeof signingAlgs)[number];
	kid: string;
	assertionAudience: string;
	certificate: SecretDraft;
	certificateHeader: 'x5c' | 'x5t#S256';
};

// Reads the shorthand without `method` as clientSecretBasic, which it means.
export function clientAuthDraftFrom(
	value: unknown,
	emptyMethod: ClientAuthMethod
): ClientAuthDraft {
	const auth = isRecord(value) ? value : undefined;
	const method = !auth
		? emptyMethod
		: auth.method === 'clientSecretPost' || auth.method === 'privateKeyJwt'
			? auth.method
			: 'clientSecretBasic';
	return {
		method,
		clientId: str(auth?.clientId),
		clientSecret: secretFrom(auth?.clientSecret),
		...privateKeyJwtFrom(auth)
	};
}

export function privateKeyJwtFrom(value: unknown): PrivateKeyJwtDraft {
	const auth = isRecord(value) ? value : undefined;
	return {
		signingKey: secretFrom(auth?.signingKey),
		alg: signingAlgs.find(alg => alg === auth?.alg) ?? 'RS256',
		kid: str(auth?.kid),
		assertionAudience: str(auth?.assertionAudience),
		certificate: secretFrom(auth?.certificate),
		certificateHeader:
			auth?.certificateHeader === 'x5c' || auth?.certificateHeader === 'x5t#S256'
				? auth.certificateHeader
				: 'x5t#S256'
	};
}

export function clientAuthDraftToValue(draft: ClientAuthDraft) {
	if (draft.method === 'none') return undefined;
	const clientId = draft.clientId.trim();
	if (draft.method === 'privateKeyJwt') {
		return { method: draft.method, clientId, ...privateKeyJwtToValue(draft) };
	}
	return { method: draft.method, clientId, clientSecret: secretToValue(draft.clientSecret) };
}

export function privateKeyJwtToValue(draft: PrivateKeyJwtDraft) {
	const certificate = secretToValue(draft.certificate);
	return {
		signingKey: secretToValue(draft.signingKey),
		alg: draft.alg,
		kid: draft.kid.trim(),
		assertionAudience: draft.assertionAudience.trim(),
		certificate,
		certificateHeader: certificate ? draft.certificateHeader : undefined
	};
}

export function ClientAuthFields(props: {
	value: ClientAuthDraft;
	help: SchemaHelp;
	at: string;
	required?: boolean;
	// A secret-based method must carry a secret, even when sent in the form body.
	secretRequired?: boolean;
	tooltip?: string;
	onChange: (next: ClientAuthDraft) => void;
}) {
	const draft = props.value;
	const patch = (next: Partial<ClientAuthDraft>) => props.onChange({ ...draft, ...next });
	const at = `${props.at}.clientAuth`;
	return (
		<>
			<FieldGroup
				label="Client authentication"
				tooltip={
					props.tooltip ??
					(props.required
						? props.help.field('CrossAppAccessEndpoint', 'clientAuth')
						: props.help.field('OAuthTokenExchangeAuth', 'clientAuth'))
				}
			>
				<EnumSelector<ClientAuthMethod>
					ariaLabel="Client authentication"
					value={draft.method}
					options={[
						...(props.required
							? []
							: [
									{
										value: 'none' as const,
										label: 'None',
										description: 'Send no client credentials.'
									}
								]),
						{
							value: 'clientSecretBasic',
							label: 'Client secret (Basic)',
							description: props.help.variant('OAuthClientAuth', 'clientSecretBasic')
						},
						{
							value: 'clientSecretPost',
							label: 'Client secret (form)',
							description: props.help.variant('OAuthClientAuth', 'clientSecretPost')
						},
						{
							value: 'privateKeyJwt',
							label: 'Private key JWT',
							description: props.help.variant('OAuthClientAuth', 'privateKeyJwt')
						}
					]}
					onChange={method => patch({ method })}
				/>
			</FieldGroup>
			{draft.method === 'none' ? null : (
				<Field label="Client ID" path={`${at}.clientId`}>
					<Input
						value={draft.clientId}
						onChange={event => patch({ clientId: event.target.value })}
						placeholder="agentgateway"
					/>
				</Field>
			)}
			{draft.method === 'clientSecretBasic' || draft.method === 'clientSecretPost' ? (
				<SecretField
					label="Client secret"
					path={`${at}.clientSecret`}
					value={draft.clientSecret}
					onChange={clientSecret => patch({ clientSecret })}
					filePlaceholder="/etc/agentgateway/client-secret"
					missing={
						(draft.method === 'clientSecretBasic' || props.secretRequired) &&
						!secretToValue(draft.clientSecret)
					}
				/>
			) : null}
			{draft.method === 'privateKeyJwt' ? (
				<PrivateKeyJwtFields value={draft} at={at} onChange={patch} />
			) : null}
		</>
	);
}

export function PrivateKeyJwtFields(props: {
	value: PrivateKeyJwtDraft;
	at: string;
	onChange: (value: PrivateKeyJwtDraft) => void;
}) {
	const { value: draft, at } = props;
	const patch = (next: Partial<PrivateKeyJwtDraft>) => props.onChange({ ...draft, ...next });
	return (
		<>
			<SecretField
				label="Signing key"
				path={`${at}.signingKey`}
				value={draft.signingKey}
				onChange={signingKey => patch({ signingKey })}
				placeholder={'-----BEGIN PRIVATE KEY-----\n...'}
				filePlaceholder="/etc/agentgateway/client-key.pem"
				multiline
				missing={!secretToValue(draft.signingKey)}
			/>
			<CollapsiblePolicySection
				icon={<SlidersHorizontal size={17} />}
				className="advanced-signing"
				title="Advanced signing settings"
				summary={draft.alg}
				defaultOpen={Boolean(
					draft.alg !== 'RS256' ||
						draft.kid ||
						draft.assertionAudience ||
						secretToValue(draft.certificate)
				)}
			>
				<div className="form-grid">
					<Field label="Algorithm">
						<EnumSelector
							ariaLabel="Client assertion algorithm"
							value={draft.alg}
							options={signingAlgs.map(alg => ({ value: alg, label: alg }))}
							onChange={alg => patch({ alg })}
						/>
					</Field>
					<Field label="Key ID" path={`${at}.kid`}>
						<Input value={draft.kid} onChange={event => patch({ kid: event.target.value })} />
					</Field>
				</div>
				<Field label="Assertion audience" path={`${at}.assertionAudience`}>
					<Input
						value={draft.assertionAudience}
						onChange={event => patch({ assertionAudience: event.target.value })}
						placeholder="https://idp.example.com/oauth2/token"
					/>
				</Field>
				<SecretField
					label="Certificate"
					path={`${at}.certificate`}
					hint="PEM certificate chain, leaf first."
					value={draft.certificate}
					onChange={certificate => patch({ certificate })}
					placeholder={'-----BEGIN CERTIFICATE-----\n...'}
					filePlaceholder="/etc/agentgateway/client-cert.pem"
					multiline
				/>
				{secretToValue(draft.certificate) ? (
					<FieldGroup label="Certificate header">
						<SegmentedControl<PrivateKeyJwtDraft['certificateHeader']>
							ariaLabel="Certificate header"
							value={draft.certificateHeader}
							options={[
								{ value: 'x5c', label: 'x5c', description: 'Certificate chain' },
								{ value: 'x5t#S256', label: 'x5t#S256', description: 'Thumbprint' }
							]}
							onChange={certificateHeader => patch({ certificateHeader })}
						/>
					</FieldGroup>
				) : null}
			</CollapsiblePolicySection>
		</>
	);
}

// -- A token read from the incoming request --

export type TokenSourceDraft = { source: AuthorizationLocationDraft; tokenType: string };

export function tokenSourceDraftFrom(value: unknown): TokenSourceDraft {
	const token = isRecord(value) ? value : {};
	return {
		source: authorizationLocationFrom(token.source),
		tokenType: str(token.tokenType)
	};
}

export function tokenSourceDraftToValue(draft: TokenSourceDraft) {
	return nonEmpty({
		source: authorizationLocationToValue(draft.source),
		tokenType: draft.tokenType.trim() || undefined
	});
}

export function TokenSourceFields(props: {
	label: string;
	tooltip?: string;
	value: TokenSourceDraft;
	help: SchemaHelp;
	defaultDescription: string;
	tokenTypePlaceholder: string;
	tokenTypeTooltip?: string;
	onChange: (next: TokenSourceDraft) => void;
}) {
	const patch = (next: Partial<TokenSourceDraft>) => props.onChange({ ...props.value, ...next });
	return (
		<FieldGroup label={props.label} tooltip={props.tooltip}>
			<CredentialLocationSetting
				value={props.value.source}
				help={props.help}
				defaultDescription={props.defaultDescription}
				description="Override where the token is read from."
				onChange={source => patch({ source })}
			/>
			<Field label="Token type" tooltip={props.tokenTypeTooltip}>
				<Input
					value={props.value.tokenType}
					onChange={event => patch({ tokenType: event.target.value })}
					placeholder={props.tokenTypePlaceholder}
				/>
			</Field>
		</FieldGroup>
	);
}

// -- Token response cache --

export type CacheDraft = { maxEntries: number | null; defaultTtl: string };

export function cacheDraftFrom(value: unknown): CacheDraft {
	const cache = isRecord(value) ? value : {};
	return {
		maxEntries: typeof cache.maxEntries === 'number' ? cache.maxEntries : null,
		defaultTtl: str(cache.defaultTtl)
	};
}

export function cacheDraftToValue(draft: CacheDraft) {
	return nonEmpty({
		maxEntries: draft.maxEntries ?? undefined,
		defaultTtl: draft.defaultTtl.trim() || undefined
	});
}

function nonEmpty<T extends Record<string, unknown>>(value: T): T | undefined {
	return Object.values(value).some(item => item !== undefined) ? value : undefined;
}

export function CacheFields(props: {
	value: CacheDraft;
	help: SchemaHelp;
	onChange: (next: CacheDraft) => void;
}) {
	const patch = (next: Partial<CacheDraft>) => props.onChange({ ...props.value, ...next });
	return (
		<div className="form-grid">
			<Field label="Cache entries" tooltip={props.help.field('TokenCacheConfig', 'maxEntries')}>
				<InputNumber
					min={0}
					precision={0}
					value={props.value.maxEntries}
					onChange={maxEntries => patch({ maxEntries })}
					placeholder="8192"
				/>
			</Field>
			<Field label="Default TTL" tooltip={props.help.field('TokenCacheConfig', 'defaultTtl')}>
				<Input
					value={props.value.defaultTtl}
					onChange={event => patch({ defaultTtl: event.target.value })}
					placeholder="300s"
				/>
			</Field>
		</div>
	);
}
