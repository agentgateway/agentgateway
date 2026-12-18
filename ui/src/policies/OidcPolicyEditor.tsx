import { Button, Input } from 'antd';
import { useContext, useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { InputSuggestions } from '@/components/InputSuggestions';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { LocalOidcConfig, OidcCredentials } from '@/gateway-config';
import { IssuerField } from '@/policies/AuthenticationFields';
import {
	PrivateKeyJwtFields,
	privateKeyJwtFrom,
	privateKeyJwtToValue
} from '@/policies/backendAuth/oauth';
import { IdentifyOnlyContext } from '@/policies/IdentifyOnly';
import { InlineRows } from '@/policies/InlineRows';
import { PolicySteps } from '@/policies/PolicyLayout';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { OidcDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

type ProviderMode = 'discovery' | 'explicit';
type SourceMode = 'url' | 'file' | 'inline';
type TokenEndpointAuth = 'clientSecretBasic' | 'clientSecretPost';

type SourceDraft = Record<SourceMode, string> & { mode: SourceMode };

const sourceModes: Array<{ value: SourceMode; label: string }> = [
	{ value: 'url', label: 'Remote URL' },
	{ value: 'file', label: 'Local file' },
	{ value: 'inline', label: 'Inline JSON' }
];

const tokenEndpointAuthOptions: Array<{
	value: TokenEndpointAuth;
	label: string;
	searchText: string;
}> = [
	{
		value: 'clientSecretBasic',
		label: 'Client secret basic',
		searchText: 'clientSecretBasic basic'
	},
	{
		value: 'clientSecretPost',
		label: 'Client secret post',
		searchText: 'clientSecretPost post'
	}
];

const credentialOptions: Array<{
	value: OidcCredentials;
	label: string;
	description: string;
}> = [
	{
		value: 'session',
		label: 'Session',
		description: 'Require a browser session; unauthenticated requests start login.'
	},
	{
		value: 'sessionOrBearer',
		label: 'Session or bearer',
		description: 'Also accept an ID token in the Authorization header.'
	},
	{
		value: 'permissive',
		label: 'Permissive',
		description: 'Identify callers when possible; only browser navigations start login.'
	},
	{
		value: 'passive',
		label: 'Passive',
		description:
			'Identify callers but never redirect or reject. Use Require authentication to enforce.'
	}
];

export function OidcPolicyEditor(props: {
	formId?: string;
	oidc: OidcDraft | null | undefined;
	defaultCredentials: OidcCredentials;
	help: SchemaHelp;
	saving: boolean;
	onSave: (oidc: OidcDraft) => void;
}) {
	const identifyOnly = useContext(IdentifyOnlyContext);
	const [step, setStep] = useState<number | null>(0);
	const hasExplicitProvider = Boolean(
		props.oidc?.authorizationEndpoint || props.oidc?.tokenEndpoint || props.oidc?.jwks
	);
	const [providerMode, setProviderMode] = useState<ProviderMode>(
		hasExplicitProvider ? 'explicit' : 'discovery'
	);
	const [issuer, setIssuer] = useState(props.oidc?.issuer ?? '');
	const [clientId, setClientId] = useState(props.oidc?.clientId ?? '');
	const [clientAuth, setClientAuth] = useState<'clientSecret' | 'privateKeyJwt'>(
		props.oidc?.privateKeyJwt ? 'privateKeyJwt' : 'clientSecret'
	);
	const [keyDraft, setKeyDraft] = useState(() => privateKeyJwtFrom(props.oidc?.privateKeyJwt));
	const privateKey = privateKeyJwtToValue(keyDraft);
	const useSecret = clientAuth === 'clientSecret';
	const [clientSecret, setClientSecret] = useState(props.oidc?.clientSecret ?? '');
	const [redirectURI, setRedirectURI] = useState(props.oidc?.redirectURI ?? '');
	const [credentials, setCredentials] = useState<OidcCredentials>(
		props.oidc?.credentials ?? props.defaultCredentials
	);
	const [scopes, setScopes] = useState(props.oidc?.scopes ?? []);
	const discoveryUrl = issuer.trim()
		? `${issuer.trim().replace(/\/+$/, '')}/.well-known/openid-configuration`
		: '';
	const [overrideDiscovery, setOverrideDiscovery] = useState(props.oidc?.discovery != null);
	const [discovery, setDiscovery] = useState<SourceDraft>(() => sourceFrom(props.oidc?.discovery));
	const [authorizationEndpoint, setAuthorizationEndpoint] = useState(
		props.oidc?.authorizationEndpoint ?? ''
	);
	const [tokenEndpoint, setTokenEndpoint] = useState(props.oidc?.tokenEndpoint ?? '');
	const [tokenEndpointAuth, setTokenEndpointAuth] = useState<TokenEndpointAuth>(
		props.oidc?.tokenEndpointAuth ?? 'clientSecretBasic'
	);
	const [jwks, setJwks] = useState<SourceDraft>(() => sourceFrom(props.oidc?.jwks));

	const selectedScopes = [...new Set(scopes.map(scope => scope.trim()).filter(Boolean))];
	const missingDiscovery = overrideDiscovery && !sourceToConfig(discovery);
	const missingAuthorization = !authorizationEndpoint.trim();
	const missingToken = !tokenEndpoint.trim();
	const missingKeys = !sourceToConfig(jwks);
	const preview = buildOidcPolicy();
	const merged = useMergedEdits(props.oidc, preview);

	function buildOidcPolicy() {
		return cleanEmpty({
			issuer,
			discovery:
				providerMode === 'discovery' && overrideDiscovery ? sourceToConfig(discovery) : undefined,
			authorizationEndpoint: providerMode === 'explicit' ? authorizationEndpoint : undefined,
			tokenEndpoint: providerMode === 'explicit' ? tokenEndpoint : undefined,
			tokenEndpointAuth: providerMode === 'explicit' && useSecret ? tokenEndpointAuth : undefined,
			jwks: providerMode === 'explicit' ? sourceToConfig(jwks) : undefined,
			clientId,
			clientSecret: useSecret ? clientSecret : undefined,
			privateKeyJwt: !useSecret && privateKey.signingKey ? privateKey : undefined,
			redirectURI,
			scopes: selectedScopes,
			credentials:
				props.oidc?.credentials || credentials !== props.defaultCredentials
					? credentials
					: undefined
		}) as OidcDraft;
	}

	function save() {
		if (
			providerMode === 'discovery'
				? missingDiscovery
				: missingAuthorization || missingToken || missingKeys
		) {
			setStep(0);
			return;
		}
		if (useSecret ? !clientSecret.trim() : !privateKey.signingKey) {
			setStep(1);
			return;
		}
		props.onSave(merged.value);
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				save();
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			{identifyOnly ? null : (
				<FieldGroup
					label="Credentials"
					tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'credentials')}
					hint={credentialOptions.find(option => option.value === credentials)?.description}
				>
					<SegmentedControl
						ariaLabel="Credentials"
						value={credentials}
						options={credentialOptions.map(({ value, label }) => ({ value, label }))}
						onChange={setCredentials}
					/>
				</FieldGroup>
			)}
			<PolicySteps
				active={step}
				onChange={setStep}
				steps={[
					{
						title: 'Provider',
						summary: issuer,
						content: (
							<>
								<IssuerField
									value={issuer}
									onChange={setIssuer}
									tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'issuer')}
								/>
								<FieldGroup
									label="Provider metadata"
									tooltip={props.help.field<LocalOidcConfig>(
										'LocalOidcConfig',
										'authorizationEndpoint',
										'OIDC provider endpoints can be discovered from the issuer or supplied explicitly.'
									)}
								>
									<SegmentedControl
										ariaLabel="Provider metadata"
										value={providerMode}
										options={[
											{ value: 'discovery', label: 'Discovery' },
											{ value: 'explicit', label: 'Explicit endpoints' }
										]}
										onChange={setProviderMode}
									/>
								</FieldGroup>

								{providerMode === 'discovery' ? (
									<>
										<div className="oidc-discovery">
											<span>
												{discoveryUrl
													? `${overrideDiscovery ? 'Default URL' : 'Discovery at'} ${discoveryUrl}`
													: 'Discovery uses the issuer URL.'}
											</span>
											<Button
												type="link"
												size="small"
												onClick={() => setOverrideDiscovery(!overrideDiscovery)}
											>
												{overrideDiscovery ? 'Use default' : 'Override'}
											</Button>
										</div>
										{overrideDiscovery && (
											<SourceEditor
												label="Discovery override"
												tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'discovery')}
												value={discovery}
												missing={missingDiscovery}
												urlPlaceholder={discoveryUrl}
												onChange={setDiscovery}
											/>
										)}
									</>
								) : (
									<>
										<Field
											label="Authorization endpoint"
											tooltip={props.help.field<LocalOidcConfig>(
												'LocalOidcConfig',
												'authorizationEndpoint'
											)}
											missing={missingAuthorization}
										>
											<Input
												value={authorizationEndpoint}
												onChange={event => setAuthorizationEndpoint(event.target.value)}
												placeholder="https://issuer.example.com/oauth2/v1/authorize"
											/>
										</Field>
										<Field
											label="Token endpoint"
											tooltip={props.help.field<LocalOidcConfig>(
												'LocalOidcConfig',
												'tokenEndpoint'
											)}
											missing={missingToken}
										>
											<Input
												value={tokenEndpoint}
												onChange={event => setTokenEndpoint(event.target.value)}
												placeholder="https://issuer.example.com/oauth2/v1/token"
											/>
										</Field>

										<SourceEditor
											label="JWKS"
											urlPlaceholder="https://issuer.example.com/.well-known/jwks.json"
											tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'jwks')}
											value={jwks}
											missing={missingKeys}
											onChange={setJwks}
										/>
									</>
								)}
							</>
						)
					},
					{
						title: 'Client',
						summary: clientId,
						content: (
							<>
								<Field
									label="Client ID"
									tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'clientId')}
									path="clientId"
								>
									<Input
										value={clientId}
										onChange={event => setClientId(event.target.value)}
										placeholder="agentgateway-browser"
									/>
								</Field>
								<FieldGroup label="Client authentication">
									<SegmentedControl
										ariaLabel="Client authentication"
										value={clientAuth}
										options={[
											{ value: 'clientSecret', label: 'Client secret' },
											{ value: 'privateKeyJwt', label: 'Private key JWT' }
										]}
										onChange={setClientAuth}
									/>
								</FieldGroup>
								{useSecret ? (
									<>
										<Field
											label="Client secret"
											tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'clientSecret')}
											path="clientSecret"
											missing={!clientSecret.trim()}
										>
											<Input
												type="text"
												className="masked-secret-input"
												autoComplete="off"
												autoCorrect="off"
												autoCapitalize="none"
												data-1p-ignore="true"
												data-lpignore="true"
												data-form-type="other"
												name="agw-oidc-client-secret"
												spellCheck={false}
												value={clientSecret}
												onChange={event => setClientSecret(event.target.value)}
												placeholder="OAuth2 client secret"
											/>
										</Field>
										{providerMode === 'explicit' && (
											<FieldGroup
												label="Token endpoint auth"
												tooltip={props.help.field<LocalOidcConfig>(
													'LocalOidcConfig',
													'tokenEndpointAuth'
												)}
											>
												<EnumSelector
													value={tokenEndpointAuth}
													ariaLabel="Token endpoint auth"
													options={tokenEndpointAuthOptions}
													schema={props.help.fieldNode<LocalOidcConfig>(
														'LocalOidcConfig',
														'tokenEndpointAuth'
													)}
													onChange={setTokenEndpointAuth}
												/>
											</FieldGroup>
										)}
									</>
								) : (
									<PrivateKeyJwtFields at="privateKeyJwt" value={keyDraft} onChange={setKeyDraft} />
								)}
								<Field
									label="Redirect URI"
									tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'redirectURI')}
									path="redirectURI"
								>
									<Input
										value={redirectURI}
										onChange={event => setRedirectURI(event.target.value)}
										placeholder="http://localhost:4000/oauth/callback"
									/>
								</Field>
							</>
						)
					},
					{
						title: 'Scopes',
						summary: ['openid', ...selectedScopes.filter(scope => scope !== 'openid')].join(', '),
						content: (
							<FieldGroup
								label="Additional scopes"
								hint="The gateway always includes openid."
								tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'scopes')}
							>
								<InlineRows
									value={scopes}
									empty=""
									addLabel="Add scope"
									deleteLabel="Remove scope"
									rowClass={() => 'policy-field-row single'}
									onChange={setScopes}
									actions={
										<InputSuggestions
											inline
											label="Additional scopes suggestions"
											suggestions={['profile', 'email', 'offline_access'].filter(
												scope => !selectedScopes.includes(scope)
											)}
											onPick={scope => {
												const next = [...scopes];
												const blank = next.findIndex(item => !item.trim());
												next[blank < 0 ? next.length : blank] = scope;
												setScopes(next);
											}}
										/>
									}
								>
									{(value, update) => (
										<Input
											aria-label="Scope"
											placeholder="profile"
											value={value}
											onChange={event => update(event.target.value)}
											onPressEnter={event => event.preventDefault()}
										/>
									)}
								</InlineRows>
							</FieldGroup>
						)
					}
				]}
			/>
		</form>
	);
}

function SourceEditor(props: {
	label: string;
	value: SourceDraft;
	onChange: (value: SourceDraft) => void;
	// As for Field.
	missing?: boolean;
	tooltip?: string;
	urlPlaceholder?: string;
}) {
	const activeMode = props.value.mode;
	const placeholder =
		activeMode === 'file'
			? './manifests/oidc/provider.json'
			: activeMode === 'url'
				? props.urlPlaceholder || 'https://issuer.example.com/.well-known/openid-configuration'
				: '{\n  "keys": []\n}';

	return (
		<FieldGroup label={props.label} tooltip={props.tooltip} missing={props.missing}>
			<div className="oidc-source">
				<SegmentedControl
					value={activeMode}
					ariaLabel={props.label}
					options={sourceModes}
					onChange={mode => props.onChange({ ...props.value, mode })}
				/>
				{activeMode === 'inline' ? (
					<MiniMonacoEditor
						language="json"
						value={props.value[activeMode]}
						onChange={value => props.onChange({ ...props.value, [activeMode]: value })}
						placeholder={placeholder}
					/>
				) : (
					<Input
						value={props.value[activeMode]}
						onChange={event => props.onChange({ ...props.value, [activeMode]: event.target.value })}
						placeholder={placeholder}
					/>
				)}
			</div>
		</FieldGroup>
	);
}

function sourceFrom(value: unknown): SourceDraft {
	const draft: SourceDraft = { mode: 'url', url: '', file: '', inline: '' };
	if (isRecord(value) && typeof value.file === 'string')
		return { ...draft, mode: 'file', file: value.file };
	if (typeof value === 'string') return { ...draft, mode: 'inline', inline: value };
	if (isRecord(value) && typeof value.url === 'string') draft.url = value.url;
	return draft;
}

function sourceToConfig(source: SourceDraft) {
	const value = source[source.mode].trim();
	if (!value) return undefined;
	if (source.mode === 'url') return { url: value };
	if (source.mode === 'file') return { file: value };
	return value;
}
