import { Button, Input } from 'antd';
import { Fingerprint, Globe2, KeyRound } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { LocalOidcConfig } from '@/gateway-config';
import { tr } from '@/i18n';
import { ListEditor } from '@/policies/ListEditor';
import { OptionCards } from '@/policies/PolicyFormControls';
import { PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { OidcDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

type ProviderMode = 'discovery' | 'explicit';
type SourceMode = 'none' | 'url' | 'file' | 'inline';
type TokenEndpointAuth = 'clientSecretBasic' | 'clientSecretPost';

type SourceDraft = {
	mode: SourceMode;
	value: string;
};

function getProviderModes(): Array<{
	value: ProviderMode;
	label: string;
	description: string;
}> {
	return [
		{
			value: 'discovery',
			label: tr('policies.oidc.modeDiscovery'),
			description: tr('policies.oidc.modeDiscoveryDescription')
		},
		{
			value: 'explicit',
			label: tr('policies.oidc.modeExplicit'),
			description: tr('policies.oidc.modeExplicitDescription')
		}
	];
}

function getSourceModes(): Array<{ value: SourceMode; label: string }> {
	return [
		{ value: 'none', label: tr('common.none') },
		{ value: 'url', label: tr('policies.jwt.jwksRemoteUrl') },
		{ value: 'file', label: tr('policies.jwt.jwksLocalFile') },
		{ value: 'inline', label: tr('policies.jwt.jwksInlineJson') }
	];
}

function getTokenEndpointAuthOptions(): Array<{
	value: TokenEndpointAuth;
	label: string;
	searchText: string;
}> {
	return [
		{
			value: 'clientSecretBasic',
			label: tr('policies.oidc.tokenAuthBasic'),
			searchText: 'clientSecretBasic basic'
		},
		{
			value: 'clientSecretPost',
			label: tr('policies.oidc.tokenAuthPost'),
			searchText: 'clientSecretPost post'
		}
	];
}

const issuerSuggestions = [
	{ label: 'Google', value: 'https://accounts.google.com' },
	{
		label: 'Microsoft Entra',
		value: 'https://login.microsoftonline.com/{tenant}/v2.0'
	},
	{ label: 'Okta', value: 'https://{yourOktaDomain}/oauth2/default' },
	{ label: 'Auth0', value: 'https://{yourDomain}.auth0.com/' },
	{ label: 'Keycloak', value: 'http://localhost:7080/realms/{realm}' }
];

export function OidcPolicyEditor(props: {
	formId?: string;
	oidc: OidcDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (oidc: OidcDraft) => void;
}) {
	const hasExplicitProvider = Boolean(
		props.oidc?.authorizationEndpoint || props.oidc?.tokenEndpoint || props.oidc?.jwks
	);
	const [providerMode, setProviderMode] = useState<ProviderMode>(
		hasExplicitProvider ? 'explicit' : 'discovery'
	);
	const [issuer, setIssuer] = useState(props.oidc?.issuer ?? '');
	const [clientId, setClientId] = useState(props.oidc?.clientId ?? '');
	const [clientSecret, setClientSecret] = useState(props.oidc?.clientSecret ?? '');
	const [redirectURI, setRedirectURI] = useState(props.oidc?.redirectURI ?? '');
	const [scopes, setScopes] = useState(props.oidc?.scopes ?? []);
	const [discovery, setDiscovery] = useState<SourceDraft>(() =>
		sourceFrom(props.oidc?.discovery, 'none')
	);
	const [authorizationEndpoint, setAuthorizationEndpoint] = useState(
		props.oidc?.authorizationEndpoint ?? ''
	);
	const [tokenEndpoint, setTokenEndpoint] = useState(props.oidc?.tokenEndpoint ?? '');
	const [tokenEndpointAuth, setTokenEndpointAuth] = useState<TokenEndpointAuth>(
		props.oidc?.tokenEndpointAuth ?? 'clientSecretBasic'
	);
	const [jwks, setJwks] = useState<SourceDraft>(() => sourceFrom(props.oidc?.jwks, 'url'));

	const preview = buildOidcPolicy();
	const merged = useMergedEdits(props.oidc, preview);

	function buildOidcPolicy() {
		return cleanEmpty({
			issuer,
			discovery: providerMode === 'discovery' ? sourceToConfig(discovery) : undefined,
			authorizationEndpoint: providerMode === 'explicit' ? authorizationEndpoint : undefined,
			tokenEndpoint: providerMode === 'explicit' ? tokenEndpoint : undefined,
			tokenEndpointAuth: providerMode === 'explicit' ? tokenEndpointAuth : undefined,
			jwks: providerMode === 'explicit' ? sourceToConfig(jwks) : undefined,
			clientId,
			clientSecret,
			redirectURI,
			scopes
		}) as OidcDraft;
	}

	function save() {
		props.onSave(merged.value);
	}

	const providerModes = getProviderModes();
	const tokenEndpointAuthOptions = getTokenEndpointAuthOptions();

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
			<PolicySection
				icon={<Fingerprint size={17} />}
				title={tr('policies.oidc.providerTitle')}
				description={tr('policies.oidc.providerDescription')}
			>
				<Field
					label={tr('policies.jwt.issuer')}
					tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'issuer')}
					path="issuer"
				>
					{(id, hintId, invalid) => (
						<>
							<Input
								id={id}
								aria-describedby={hintId}
								aria-invalid={invalid}
								value={issuer}
								onChange={event => setIssuer(event.target.value)}
								placeholder="https://issuer.example.com"
							/>
							<div className="suggestion-row">
								{issuerSuggestions.map(suggestion => (
									<Button
										className="table-action"
										size="small"
										key={suggestion.label}
										onClick={() => setIssuer(suggestion.value)}
									>
										{suggestion.label}
									</Button>
								))}
							</div>
						</>
					)}
				</Field>

				<FieldGroup
					label={tr('policies.oidc.providerMetadata')}
					tooltip={props.help.field<LocalOidcConfig>(
						'LocalOidcConfig',
						'authorizationEndpoint',
						tr('policies.oidc.providerMetadataTooltip')
					)}
				>
					<OptionCards value={providerMode} options={providerModes} onChange={setProviderMode} />
				</FieldGroup>

				{providerMode === 'discovery' ? (
					<SourceEditor
						label={tr('policies.oidc.discoveryOverride')}
						tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'discovery')}
						value={discovery}
						missing={discovery.mode === 'none' ? undefined : !discovery.value.trim()}
						optionalText={tr('policies.oidc.discoveryDefaultHint')}
						onChange={setDiscovery}
					/>
				) : (
					<>
						<Field
							label={tr('policies.oidc.authorizationEndpoint')}
							tooltip={props.help.field<LocalOidcConfig>(
								'LocalOidcConfig',
								'authorizationEndpoint'
							)}
							missing={!authorizationEndpoint.trim()}
						>
							<Input
								value={authorizationEndpoint}
								onChange={event => setAuthorizationEndpoint(event.target.value)}
								placeholder="https://issuer.example.com/oauth2/v1/authorize"
							/>
						</Field>
						<Field
							label={tr('policies.oidc.tokenEndpoint')}
							tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'tokenEndpoint')}
							missing={!tokenEndpoint.trim()}
						>
							<Input
								value={tokenEndpoint}
								onChange={event => setTokenEndpoint(event.target.value)}
								placeholder="https://issuer.example.com/oauth2/v1/token"
							/>
						</Field>
						<FieldGroup
							label={tr('policies.oidc.tokenEndpointAuth')}
							tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'tokenEndpointAuth')}
						>
							<EnumSelector
								value={tokenEndpointAuth}
								ariaLabel={tr('policies.oidc.tokenEndpointAuth')}
								options={tokenEndpointAuthOptions}
								schema={props.help.fieldNode<LocalOidcConfig>(
									'LocalOidcConfig',
									'tokenEndpointAuth'
								)}
								onChange={setTokenEndpointAuth}
							/>
						</FieldGroup>
						<SourceEditor
							label={tr('policies.oidc.jwks')}
							tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'jwks')}
							value={jwks}
							missing={!sourceToConfig(jwks)}
							onChange={setJwks}
						/>
					</>
				)}
			</PolicySection>

			<PolicySection
				icon={<KeyRound size={17} />}
				title={tr('policies.oidc.clientTitle')}
				description={tr('policies.oidc.clientDescription')}
			>
				<Field
					label={tr('policies.mcpAuth.clientId')}
					tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'clientId')}
					path="clientId"
				>
					<Input
						value={clientId}
						onChange={event => setClientId(event.target.value)}
						placeholder="agentgateway-browser"
					/>
				</Field>
				<Field
					label={tr('policies.oidc.clientSecret')}
					tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'clientSecret')}
					path="clientSecret"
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
						placeholder={tr('policies.oidc.clientSecretPlaceholder')}
					/>
				</Field>
				<Field
					label={tr('policies.oidc.redirectUri')}
					tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'redirectURI')}
					path="redirectURI"
				>
					<Input
						value={redirectURI}
						onChange={event => setRedirectURI(event.target.value)}
						placeholder="http://localhost:4000/oauth/callback"
					/>
				</Field>
			</PolicySection>

			<PolicySection
				icon={<Globe2 size={17} />}
				title={tr('policies.oidc.scopesTitle')}
				description={tr('policies.oidc.scopesDescription')}
			>
				<ListEditor
					label={tr('policies.oidc.additionalScopes')}
					tooltip={props.help.field<LocalOidcConfig>('LocalOidcConfig', 'scopes')}
					values={scopes}
					placeholder="profile"
					emptyText={tr('policies.oidc.noAdditionalScopes')}
					suggestions={['profile', 'email', 'offline_access']}
					onChange={setScopes}
				/>
			</PolicySection>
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
	optionalText?: string;
}) {
	const activeMode = props.value.mode;
	const sourceModes = getSourceModes();
	const placeholder =
		activeMode === 'file'
			? './manifests/oidc/provider.json'
			: activeMode === 'url'
				? 'https://issuer.example.com/.well-known/openid-configuration'
				: '{\n  "keys": []\n}';

	return (
		<FieldGroup label={props.label} tooltip={props.tooltip} missing={props.missing}>
			<div className="oidc-source">
				<EnumSelector
					value={activeMode}
					ariaLabel={props.label}
					options={sourceModes}
					onChange={mode =>
						props.onChange({
							mode,
							value: mode === 'none' ? '' : props.value.value
						})
					}
				/>
				{activeMode === 'none' ? (
					<div className="empty-inline">
						{props.optionalText ?? tr('policies.oidc.noSourceConfigured')}
					</div>
				) : activeMode === 'inline' ? (
					<MiniMonacoEditor
						language="json"
						value={props.value.value}
						onChange={value => props.onChange({ ...props.value, value })}
						placeholder={placeholder}
					/>
				) : (
					<Input
						value={props.value.value}
						onChange={event => props.onChange({ ...props.value, value: event.target.value })}
						placeholder={placeholder}
					/>
				)}
			</div>
		</FieldGroup>
	);
}

function sourceFrom(value: unknown, emptyMode: SourceMode): SourceDraft {
	if (isRecord(value) && typeof value.url === 'string') return { mode: 'url', value: value.url };
	if (isRecord(value) && typeof value.file === 'string') return { mode: 'file', value: value.file };
	if (typeof value === 'string') return { mode: 'inline', value };
	return { mode: emptyMode, value: '' };
}

function sourceToConfig(source: SourceDraft) {
	const value = source.value.trim();
	if (source.mode === 'none' || !value) return undefined;
	if (source.mode === 'url') return { url: value };
	if (source.mode === 'file') return { file: value };
	return value;
}
