import { Input, InputNumber } from 'antd';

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
import { isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

const str = (value: unknown) => (typeof value === 'string' ? value : '');

// -- Token endpoint: a backend reference plus the path to post to --

export type EndpointDraft = {
	kind: 'host' | 'service' | 'backend';
	host: string;
	service: string;
	port: number | null;
	backend: string;
	path: string;
	policies: Record<string, unknown> | null;
};

export function endpointDraftFrom(value: Record<string, unknown>): EndpointDraft {
	const service = isRecord(value.service) ? value.service : undefined;
	return {
		kind: service ? 'service' : 'backend' in value ? 'backend' : 'host',
		host: str(value.host),
		service: str(service?.name),
		port: typeof service?.port === 'number' ? service.port : null,
		backend: str(value.backend),
		path: str(value.path),
		policies: isRecord(value.policies) ? value.policies : null
	};
}

export function endpointDraftToValue(draft: EndpointDraft) {
	return {
		host: draft.kind === 'host' ? draft.host.trim() : undefined,
		service:
			draft.kind === 'service'
				? { name: draft.service.trim(), port: draft.port ?? undefined }
				: undefined,
		backend: draft.kind === 'backend' ? draft.backend.trim() : undefined,
		path: draft.path.trim(),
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
			<FieldGroup label="Token endpoint">
				<div className="policy-editor-stack compact">
					<SegmentedControl<EndpointDraft['kind']>
						ariaLabel="Token endpoint kind"
						value={draft.kind}
						options={[
							{ value: 'host', label: 'URL or host' },
							{ value: 'service', label: 'Service' },
							{ value: 'backend', label: 'Backend' }
						]}
						onChange={kind => patch({ kind })}
					/>
					{draft.kind === 'host' ? (
						<Input
							aria-label="Token endpoint host"
							value={draft.host}
							onChange={event => patch({ host: event.target.value })}
							placeholder="https://idp.example.com/oauth2/token"
						/>
					) : draft.kind === 'service' ? (
						<div className="form-grid">
							<Input
								aria-label="Token endpoint service"
								value={draft.service}
								onChange={event => patch({ service: event.target.value })}
								placeholder="default/token-service"
							/>
							<InputNumber
								aria-label="Token endpoint port"
								min={0}
								max={65535}
								precision={0}
								value={draft.port}
								onChange={port => patch({ port })}
								placeholder="8080"
							/>
						</div>
					) : (
						<Input
							aria-label="Token endpoint backend"
							value={draft.backend}
							onChange={event => patch({ backend: event.target.value })}
							placeholder="token-backend"
						/>
					)}
				</div>
			</FieldGroup>
			<Field
				label="Path"
				path={`${props.at}.path`}
				tooltip={props.help.field('OAuthTokenExchangeAuth', 'path')}
				hint={draft.kind === 'host' ? 'Or include the path in the URL above.' : undefined}
			>
				<Input
					value={draft.path}
					onChange={event => patch({ path: event.target.value })}
					placeholder="/oauth2/token"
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

export type ClientAuthDraft = {
	method: ClientAuthMethod;
	clientId: string;
	clientSecret: SecretDraft;
	signingKey: SecretDraft;
	alg: (typeof signingAlgs)[number];
	kid: string;
	assertionAudience: string;
	certificate: SecretDraft;
	certificateHeader: 'none' | 'x5c' | 'x5t#S256';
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
		signingKey: secretFrom(auth?.signingKey),
		alg: signingAlgs.find(alg => alg === auth?.alg) ?? 'RS256',
		kid: str(auth?.kid),
		assertionAudience: str(auth?.assertionAudience),
		certificate: secretFrom(auth?.certificate),
		certificateHeader:
			auth?.certificateHeader === 'x5c' || auth?.certificateHeader === 'x5t#S256'
				? auth.certificateHeader
				: 'none'
	};
}

export function clientAuthDraftToValue(draft: ClientAuthDraft) {
	if (draft.method === 'none') return undefined;
	const clientId = draft.clientId.trim();
	if (draft.method === 'privateKeyJwt') {
		const certificate = secretToValue(draft.certificate);
		return {
			method: draft.method,
			clientId,
			signingKey: secretToValue(draft.signingKey),
			alg: draft.alg,
			kid: draft.kid.trim(),
			assertionAudience: draft.assertionAudience.trim(),
			certificate,
			certificateHeader:
				certificate && draft.certificateHeader !== 'none' ? draft.certificateHeader : undefined
		};
	}
	return { method: draft.method, clientId, clientSecret: secretToValue(draft.clientSecret) };
}

export function ClientAuthFields(props: {
	value: ClientAuthDraft;
	help: SchemaHelp;
	at: string;
	required?: boolean;
	onChange: (next: ClientAuthDraft) => void;
}) {
	const draft = props.value;
	const patch = (next: Partial<ClientAuthDraft>) => props.onChange({ ...draft, ...next });
	const at = `${props.at}.clientAuth`;
	return (
		<>
			<FieldGroup
				label="Client authentication"
				tooltip={props.help.field('OAuthTokenExchangeAuth', 'clientAuth')}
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
							description: 'client_id and client_secret in the Authorization header.'
						},
						{
							value: 'clientSecretPost',
							label: 'Client secret (form)',
							description: 'client_id and client_secret in the request body.'
						},
						{
							value: 'privateKeyJwt',
							label: 'Private key JWT',
							description: 'A signed client assertion (RFC 7523).'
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
					missing={draft.method === 'clientSecretBasic' && !secretToValue(draft.clientSecret)}
				/>
			) : null}
			{draft.method === 'privateKeyJwt' ? (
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
						hint="Optional PEM chain, leaf first, for endpoints that verify it."
						value={draft.certificate}
						onChange={certificate => patch({ certificate })}
						placeholder={'-----BEGIN CERTIFICATE-----\n...'}
						filePlaceholder="/etc/agentgateway/client-cert.pem"
						multiline
					/>
					{secretToValue(draft.certificate) ? (
						<FieldGroup label="Certificate header">
							<SegmentedControl<ClientAuthDraft['certificateHeader']>
								ariaLabel="Certificate header"
								value={draft.certificateHeader}
								options={[
									{ value: 'none', label: 'None' },
									{ value: 'x5c', label: 'x5c', description: 'Certificate chain' },
									{ value: 'x5t#S256', label: 'x5t#S256', description: 'Thumbprint' }
								]}
								onChange={certificateHeader => patch({ certificateHeader })}
							/>
						</FieldGroup>
					) : null}
				</>
			) : null}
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
