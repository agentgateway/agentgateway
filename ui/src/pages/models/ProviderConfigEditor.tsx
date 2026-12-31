import { Button, Dropdown, Input } from 'antd';
import { Ban, ExternalLink, FileText, KeyRound, Variable } from 'lucide-react';
import { type ReactNode, useEffect, useState } from 'react';

import { CloudRegionCombobox } from '@/components/CloudRegionCombobox';
import { UnsupportedInForm } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import {
	Field,
	FieldGroup,
	SegmentedControl,
	useResetDrawerValidation
} from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import { SecretInput } from '@/components/SecretInput';
import { SourcedInput, type SourceOption } from '@/components/SourcedInput';
import {
	invalidProviderApiKey,
	providerDisplayName,
	providerLabel,
	providerReferenceName,
	visibleProviderNames
} from '@/config';
import type { AwsAssumeRole } from '@/gateway-config';
import { useRuntimeInfo } from '@/hooks';
import { CustomFormats } from '@/pages/models/CustomFormats';
import {
	type AuthKind,
	type BackendAuthDraft,
	BackendAuthFields,
	backendAuthDraft,
	backendAuthDraftValue,
	backendAuthKind,
	backendAuthOptions
} from '@/policies/backendAuth';
import { AssumeRoleSetting } from '@/policies/backendAuth/AssumeRoleSetting';
import {
	type AzureDraft,
	AzureIdentityFields,
	azureDraftFrom,
	azureDraftToValue
} from '@/policies/backendAuth/azure';
import { SecretField, secretFrom, secretToValue } from '@/policies/backendAuth/common';
import { endpointFits } from '@/policies/backendAuth/oauth';
import {
	PassthroughFields,
	passthroughDraftFromValue,
	passthroughDraftToValue
} from '@/policies/backendAuth/passthrough';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import { canonicalProviderName, providerKeyOptions } from '@/providerName';
import type { SchemaHelp } from '@/schemaHelp';
import type {
	CanonicalProviderAuth,
	CustomProvider,
	LlmModel,
	LlmParams,
	LlmProvider,
	ModelProvider,
	ProviderAuth,
	ProviderName,
	SecretFromFile
} from '@/types';

function incompleteOAuthClientCredentials(auth: LlmModel['auth']) {
	if (typeof auth !== 'object' || !auth || !('oauthClientCredentials' in auth)) return false;
	const cc = auth.oauthClientCredentials;
	const clientAuth: Record<string, unknown> =
		isRecord(cc) && isRecord(cc.clientAuth) ? cc.clientAuth : {};
	const secret =
		clientAuth.method === 'privateKeyJwt' ? clientAuth.signingKey : clientAuth.clientSecret;
	return (
		typeof clientAuth.clientId !== 'string' ||
		!clientAuth.clientId.trim() ||
		!(typeof secret === 'string' ? secret.trim() : isRecord(secret) && secret.file)
	);
}

export function connectionErrors(connection: Pick<LlmModel, 'provider' | 'auth' | 'params'>) {
	const apiKeyError = incompleteOAuthClientCredentials(connection.auth)
		? 'Enter a client ID and client secret.'
		: invalidProviderApiKey(connection.params?.apiKey)
			? 'Enter an API key, or choose No API key.'
			: null;
	const workspaceError =
		canonicalProviderName(providerLabel(connection.provider)) === 'databricks' &&
		!connection.params?.databricksWorkspace?.trim()
			? 'Enter a Databricks workspace.'
			: null;
	return { apiKeyError, workspaceError };
}

export function ProviderConfigEditor(props: {
	provider: ModelProvider | null;
	params?: LlmParams;
	auth?: ProviderAuth | null;
	providers?: LlmProvider[];
	help: SchemaHelp;
	apiKeyError?: string | null;
	workspaceError?: string | null;
	// Shows only the provider picker or only its credentials and settings.
	section: 'provider' | 'credentials';
	onProviderReselect?: () => void;
	onProviderChange: (provider: ModelProvider, params: LlmParams) => void;
	onParamsChange: (params: LlmParams) => void;
	onAuthChange?: (auth: ProviderAuth | null) => void;
}) {
	const hints = useRuntimeInfo().data?.modelHints;
	const providerReference = providerReferenceName(props.provider);
	// Canonical, so `openAI` in the config selects the OpenAI option.
	const provider = canonicalProviderName(providerLabel(props.provider)) as ProviderName;
	const providerChoices = [
		...visibleProviderNames(true).filter(name => name !== 'custom'),
		'custom' as const
	];
	const selectedProviderValue = providerReference
		? `provider:${providerReference}`
		: provider
			? `builtin:${provider}`
			: '';
	const azureResourceType = props.params?.azureResourceType ?? 'openAI';
	// Every provider honours a base URL; outside Ollama it is shown only once set.
	const [hadBaseUrl] = useState(() => Boolean(props.params?.baseUrl));
	const showBaseUrl =
		provider === 'ollama' ||
		(provider !== 'custom' && (hadBaseUrl || Boolean(props.params?.baseUrl)));
	const options = [
		...(props.providers ?? []).map(item => {
			const itemProvider = providerLabel(item.provider) as ProviderName;

			return {
				value: `provider:${item.name}`,
				label: (
					<>
						{item.name} <small className="muted">configured</small>
					</>
				),
				icon: <ProviderIcon provider={itemProvider} />
			};
		}),
		...providerChoices.map(name => ({
			value: `builtin:${name}`,
			label: providerDisplayName(name),
			icon: <ProviderIcon provider={name} />
		}))
	];

	function patchParams(value: Partial<LlmParams>) {
		props.onParamsChange({ ...(props.params ?? {}), ...value });
	}

	function setProvider(nextProvider: ProviderName) {
		const { preferred } = providerKeyOptions(nextProvider, hints?.apiKeyEnvVars);
		let apiKey: string | null = providersWithoutApiKey.has(nextProvider) ? null : '';
		if (preferred && !props.params?.baseUrl) {
			apiKey = `$${preferred}`;
		}
		props.onAuthChange?.(null);
		props.onProviderChange(
			nextProvider === 'custom' ? { custom: { formats: [{ type: 'completions' }] } } : nextProvider,
			{
				...(props.params ?? {}),
				...(nextProvider === 'bedrock' && {
					awsRegion: props.params?.awsRegion ?? hints?.clouds?.aws.region
				}),
				...(nextProvider === 'vertex' && {
					vertexProject: props.params?.vertexProject ?? hints?.clouds?.gcp.project,
					vertexRegion: props.params?.vertexRegion ?? hints?.clouds?.gcp.location
				}),
				apiKey,
				...(nextProvider === 'azure' ? { azureResourceType: 'openAI' } : {})
			}
		);
	}

	useEffect(() => {
		if (
			props.section === 'credentials' &&
			provider === 'azure' &&
			!props.params?.azureResourceType
		) {
			props.onParamsChange({ ...(props.params ?? {}), azureResourceType: 'openAI' });
		}
	}, [props.onParamsChange, props.params, provider, props.section]);

	function setProviderChoice(value: string) {
		if (value.startsWith('provider:')) {
			const reference = value.slice('provider:'.length);
			props.onAuthChange?.(null);
			props.onProviderChange(
				{ reference },
				props.params?.model ? { model: props.params.model } : {}
			);
			return;
		}
		setProvider(value.replace(/^builtin:/, '') as ProviderName);
	}

	return (
		<>
			{props.section === 'credentials' ? null : (
				<FieldGroup
					label="Provider"
					path="provider"
					tooltip={props.help.field<LlmModel>('LocalLLMModels', 'provider')}
				>
					<div className="provider-tiles">
						{options.map(option => (
							<button
								key={option.value}
								type="button"
								className={
									option.value === selectedProviderValue
										? 'provider-tile selected'
										: 'provider-tile'
								}
								aria-pressed={option.value === selectedProviderValue}
								onClick={() => {
									if (option.value === selectedProviderValue) props.onProviderReselect?.();
									else setProviderChoice(option.value);
								}}
							>
								{option.icon}
								<span>{option.label}</span>
							</button>
						))}
					</div>
				</FieldGroup>
			)}

			{props.section !== 'provider' && props.provider && !providerReference ? (
				<div className="provider-connection">
					<ProviderAuthentication
						workspace={props.params?.databricksWorkspace ?? undefined}
						key={provider}
						provider={provider}
						auth={props.auth}
						apiKey={props.params?.apiKey}
						help={props.help}
						onChange={(auth, apiKey) => {
							patchParams({ apiKey });
							props.onAuthChange?.(auth);
						}}
					>
						{provider === 'bedrock' ? (
							<AwsCredentials value={props.auth} help={props.help} onChange={props.onAuthChange} />
						) : provider === 'vertex' ? (
							<GcpCredentials value={props.auth} onChange={props.onAuthChange} />
						) : provider === 'databricks' ? (
							<DatabricksCredentials
								auth={props.auth}
								workspace={props.params?.databricksWorkspace ?? ''}
								apiKey={props.params?.apiKey}
								apiKeyError={props.apiKeyError}
								help={props.help}
								onAuthChange={props.onAuthChange}
								onApiKeyChange={apiKey => patchParams({ apiKey })}
							/>
						) : provider === 'azure' ? (
							<AzureCredentials
								auth={props.auth}
								help={props.help}
								apiKey={props.params?.apiKey}
								apiKeyError={props.apiKeyError}
								onAuthChange={props.onAuthChange}
								onApiKeyChange={apiKey => patchParams({ apiKey })}
							/>
						) : (
							<KeyOrPassthroughCredentials
								key={provider}
								provider={provider}
								auth={props.auth}
								apiKey={props.params?.apiKey}
								apiKeyError={props.apiKeyError}
								help={props.help}
								onAuthChange={props.onAuthChange}
								onApiKeyChange={apiKey => patchParams({ apiKey })}
							/>
						)}
					</ProviderAuthentication>
					{provider === 'vertex' ? (
						<div className="form-grid">
							<Field
								label="Vertex project"
								tooltip={props.help.field<LlmParams>(
									'LocalLLMParams',
									'vertexProject',
									'Google Cloud project used for Vertex AI requests.'
								)}
							>
								<Input
									value={props.params?.vertexProject ?? ''}
									onChange={event => patchParams({ vertexProject: event.target.value || null })}
								/>
							</Field>
							<Field
								label="Vertex region"
								tooltip={props.help.field<LlmParams>(
									'LocalLLMParams',
									'vertexRegion',
									'Google Cloud region used for Vertex AI requests.'
								)}
								hint="Optional. If unset, Vertex uses global."
							>
								<CloudRegionCombobox
									cloud="google"
									ariaLabel="Vertex region"
									value={props.params?.vertexRegion ?? ''}
									onChange={value => patchParams({ vertexRegion: value || null })}
									placeholder="us-central1"
								/>
							</Field>
						</div>
					) : null}
					{provider === 'bedrock' ? (
						<Field
							label="AWS region"
							tooltip={props.help.field<LlmParams>(
								'LocalLLMParams',
								'awsRegion',
								'AWS region used for Bedrock requests.'
							)}
						>
							<CloudRegionCombobox
								cloud="aws"
								ariaLabel="AWS region"
								value={props.params?.awsRegion ?? ''}
								onChange={value => patchParams({ awsRegion: value || null })}
								placeholder="us-west-2"
							/>
						</Field>
					) : null}
					{provider === 'bedrock' ? (
						<FieldGroup
							label="Bedrock endpoint"
							tooltip="Mantle supports native Anthropic and OpenAI APIs, including supported server-side tools and background requests. It requires Mantle-specific AWS permissions. Choose Runtime for existing Bedrock deployments, inline Bedrock guardrails, cross-region inference, or Claude structured outputs. Bedrock guardrails configured on the Guardrails page work with either endpoint. Prefer modes automatically select the other endpoint for models the catalog lists as available only there; unknown models use your preference. Inline guardrails prevent fallback to Mantle and cannot be combined with either Mantle mode. Only modes force the selected endpoint for chat, so unsupported models fail. Neither mode retries failed requests on the other endpoint. Embeddings and reranking are unaffected."
						>
							<EnumSelector<NonNullable<LlmParams['bedrockEndpointPreference']>>
								ariaLabel="Bedrock endpoint"
								value={props.params?.bedrockEndpointPreference ?? 'runtimePreferred'}
								onChange={bedrockEndpointPreference => patchParams({ bedrockEndpointPreference })}
								options={[
									{ value: 'runtimePreferred', label: 'Prefer Runtime' },
									{ value: 'mantlePreferred', label: 'Prefer Mantle' },
									{ value: 'mantleOnly', label: 'Mantle only (advanced)' },
									{ value: 'runtimeOnly', label: 'Runtime only (advanced)' }
								]}
								schema={props.help.fieldNode<LlmParams>(
									'LocalLLMParams',
									'bedrockEndpointPreference'
								)}
							/>
						</FieldGroup>
					) : null}
					{showBaseUrl ? (
						<Field
							label="Base URL"
							tooltip={props.help.field<LlmParams>(
								'LocalLLMParams',
								'baseUrl',
								"Override the provider's default endpoint."
							)}
							hint={
								provider === 'ollama'
									? 'Optional. Defaults to http://localhost:11434/v1.'
									: "Optional. Clear to use the provider's default endpoint."
							}
						>
							<Input
								value={props.params?.baseUrl ?? ''}
								onChange={event => patchParams({ baseUrl: event.target.value || null })}
								placeholder={provider === 'ollama' ? 'http://localhost:11434/v1' : undefined}
							/>
						</Field>
					) : null}
					{provider === 'databricks' ? (
						<Field
							label="Workspace"
							tooltip={props.help.field<LlmParams>('LocalLLMParams', 'databricksWorkspace')}
							className={props.workspaceError ? 'invalid' : undefined}
							hint={props.workspaceError ?? 'The host from your workspace URL.'}
						>
							<Input
								value={props.params?.databricksWorkspace ?? ''}
								onChange={event => {
									const workspace = event.target.value;
									patchParams({ databricksWorkspace: workspace || null });
									const auth = canonicalAuth(props.auth, 'oauthClientCredentials');
									if (
										auth &&
										databricksFormFits(auth.oauthClientCredentials) &&
										auth.oauthClientCredentials.host ===
											databricksTokenUrl(props.params?.databricksWorkspace ?? '')
									) {
										props.onAuthChange?.(databricksAuth(auth, workspace));
									}
								}}
								placeholder="my-workspace.cloud.databricks.com"
							/>
						</Field>
					) : null}
					{provider === 'azure' ? (
						<div className="form-grid">
							<Field
								label="Azure resource name"
								tooltip={props.help.field<LlmParams>('LocalLLMParams', 'azureResourceName')}
							>
								<Input
									value={props.params?.azureResourceName ?? ''}
									onChange={event =>
										patchParams({
											azureResourceName: event.target.value || null
										})
									}
								/>
							</Field>
							<Field
								label="Azure API version"
								tooltip={props.help.field<LlmParams>('LocalLLMParams', 'azureApiVersion')}
								hint="Optional. Leave unset to use the gateway default."
							>
								<Input
									value={props.params?.azureApiVersion ?? ''}
									onChange={event => patchParams({ azureApiVersion: event.target.value || null })}
								/>
							</Field>
							<FieldGroup
								label="Azure resource type"
								tooltip={props.help.field<LlmParams>('LocalLLMParams', 'azureResourceType')}
							>
								<EnumSelector
									ariaLabel="Azure resource type"
									value={azureResourceType}
									options={[
										{ value: 'openAI', label: 'OpenAI' },
										{ value: 'foundry', label: 'Foundry' }
									]}
									schema={props.help.node([
										'$defs',
										'LocalLLMParams',
										'properties',
										'azureResourceType'
									])}
									onChange={value => patchParams({ azureResourceType: value })}
								/>
							</FieldGroup>
							{azureResourceType === 'foundry' ? (
								<Field
									label="Azure project name"
									tooltip={props.help.field<LlmParams>('LocalLLMParams', 'azureProjectName')}
								>
									<Input
										value={props.params?.azureProjectName ?? ''}
										onChange={event =>
											patchParams({
												azureProjectName: event.target.value || null
											})
										}
									/>
								</Field>
							) : null}
						</div>
					) : null}
					{provider === 'custom' &&
					props.provider &&
					typeof props.provider !== 'string' &&
					'custom' in props.provider ? (
						<CustomProviderSettings
							provider={props.provider}
							params={props.params}
							help={props.help}
							onProviderChange={nextProvider =>
								props.onProviderChange(nextProvider, props.params ?? {})
							}
							onParamsChange={props.onParamsChange}
						/>
					) : null}
				</div>
			) : null}
		</>
	);
}

function CustomProviderSettings(props: {
	provider: Extract<ModelProvider, { custom: unknown }>;
	params?: LlmParams;
	help: SchemaHelp;
	onProviderChange: (provider: ModelProvider) => void;
	onParamsChange: (params: LlmParams) => void;
}) {
	const fakeModel: LlmModel = {
		name: '',
		provider: props.provider,
		params: props.params
	};

	return (
		<section className="policy-form-section">
			<div className="policy-form-section-header">
				<span className="policy-form-section-icon">
					<ProviderIcon provider="custom" />
				</span>
				<div>
					<h4>Custom provider</h4>
					<p>
						Use this when the upstream exposes one or more LLM-compatible HTTP APIs at your own
						endpoint.
					</p>
				</div>
			</div>
			<div className="policy-form-section-body">
				<Field label="Base URL" tooltip={props.help.field<LlmParams>('LocalLLMParams', 'baseUrl')}>
					<Input
						value={props.params?.baseUrl ?? ''}
						onChange={event =>
							props.onParamsChange({
								...(props.params ?? {}),
								baseUrl: event.target.value || null
							})
						}
						placeholder="https://llm.internal.example.com"
					/>
				</Field>
				<div className="section-heading compact">
					<h3>Route formats</h3>
					<p>
						{props.help.field<CustomProvider>(
							'CustomProvider',
							'formats',
							'Select each API shape this custom provider supports. Optional path overrides are appended to the base URL.'
						)}
					</p>
				</div>
				<CustomFormats
					model={fakeModel}
					help={props.help}
					setModel={value => {
						const next = typeof value === 'function' ? value(fakeModel) : value;
						props.onProviderChange(next.provider);
					}}
				/>
			</div>
		</section>
	);
}

// Providers whose credentials come from cloud auth or that commonly run without a key.
const providersWithoutApiKey = new Set<ProviderName>([
	'copilot',
	'bedrock',
	'vertex',
	'azure',
	'ollama',
	'custom'
]);

const providersWithPassthrough = new Set<ProviderName>(['azure', 'databricks', 'custom', 'ollama']);

function standardAuth(
	provider: ProviderName,
	auth: ProviderAuth | null | undefined,
	workspace?: string
) {
	if (auth == null) return true;
	switch (backendAuthKind(auth)) {
		case 'aws':
			return provider === 'bedrock';
		case 'azure':
			return provider === 'azure';
		case 'gcp':
			return provider === 'vertex';
		case 'copilot':
			return provider === 'copilot';
		case 'passthrough':
			return providersWithPassthrough.has(provider);
		case 'oauthClientCredentials': {
			const cc = canonicalAuth(auth, 'oauthClientCredentials')?.oauthClientCredentials;
			return (
				provider === 'databricks' &&
				cc &&
				databricksFormFits(cc) &&
				cc.host === databricksTokenUrl(workspace ?? '')
			);
		}
		default:
			return false;
	}
}

function ProviderAuthentication(props: {
	workspace?: string;
	provider: ProviderName;
	auth?: ProviderAuth | null;
	apiKey?: LlmParams['apiKey'];
	help: SchemaHelp;
	children: ReactNode;
	onChange: (auth: ProviderAuth | null, apiKey: LlmParams['apiKey']) => void;
}) {
	const { provider, auth, apiKey } = props;
	const clouds = useRuntimeInfo().data?.modelHints?.clouds;
	const detectedCloud =
		provider === 'bedrock' && clouds?.aws.credentials
			? 'AWS'
			: provider === 'vertex' && clouds?.gcp.credentials
				? 'Google Cloud'
				: provider === 'azure' && clouds?.azure.credentials
					? 'Azure'
					: null;
	const [draft, setDraft] = useState(() =>
		backendAuthDraft(standardAuth(provider, auth, props.workspace) ? null : auth, true)
	);

	const [standard, setStandard] = useState<{
		auth?: ProviderAuth | null;
		apiKey?: LlmParams['apiKey'];
	}>({ auth: null, apiKey: providersWithoutApiKey.has(provider) ? null : '' });
	const reset = useResetDrawerValidation();
	if (draft.kind === 'raw')
		return <UnsupportedInForm supports="a single authentication method with a host target" />;
	const methods: AuthKind[] = [
		'none',
		'oauthTokenExchange',
		'oauthClientCredentials',
		'crossAppAccess',
		'jwtSign',
		'key'
	];
	if (!providersWithPassthrough.has(provider)) methods.push('passthrough');
	if (provider !== 'bedrock') methods.push('aws');
	if (provider !== 'vertex') methods.push('gcp');
	if (provider !== 'azure') methods.push('azure');
	if (provider === 'custom') methods.push('copilot');
	function change(next: BackendAuthDraft) {
		if (draft.kind === 'none') reset();
		setDraft(next);
		if (next.kind === 'none') {
			props.onChange(standard.auth ?? null, standard.apiKey);
			return;
		}
		if (draft.kind === 'none') setStandard({ auth, apiKey });
		const value = backendAuthDraftValue(next);
		props.onChange(value as CanonicalProviderAuth, null);
	}
	return (
		<div className="provider-auth">
			{draft.kind !== 'none' ? (
				<BackendAuthFields
					draft={draft}
					standardLabel="Standard authentication"
					methods={methods}
					help={props.help}
					onChange={change}
				/>
			) : (
				<>
					{props.children}
					{detectedCloud && (
						<small>
							Gateway detected {detectedCloud} authentication settings. Access is unverified.
						</small>
					)}
					<Dropdown
						trigger={['click']}
						menu={{
							items: methods.flatMap(method => {
								const option = backendAuthOptions.find(option => option.value === method);
								return option
									? [
											{
												key: method,
												icon: option.icon,
												label: option.label,
												onClick: () => change({ ...draft, kind: method })
											}
										]
									: [];
							})
						}}
					>
						<Button type="link" size="small" className="provider-auth-toggle">
							Advanced authentication
						</Button>
					</Dropdown>
				</>
			)}
		</div>
	);
}

type AwsCredentialMode = 'ambient' | 'static';

type AzureCredentialMode = AzureDraft['mode'] | 'apiKey' | 'passthrough';

type ProviderAuthKey = 'aws' | 'gcp' | 'azure' | 'oauthClientCredentials';
type ProviderAuthVariant<K extends ProviderAuthKey> = Extract<
	CanonicalProviderAuth,
	Record<K, unknown>
>;

function canonicalAuth<K extends ProviderAuthKey>(
	auth: ProviderAuth | null | undefined,
	key: K
): ProviderAuthVariant<K> | null {
	return typeof auth === 'object' && auth !== null && key in auth
		? (auth as ProviderAuthVariant<K>)
		: null;
}

function AwsCredentials(props: {
	value?: ProviderAuth | null;
	help: SchemaHelp;
	onChange?: (auth: CanonicalProviderAuth | null) => void;
}) {
	const aws = canonicalAuth(props.value, 'aws')?.aws ?? null;
	const staticAws = aws && 'accessKeyId' in aws ? aws : null;
	const [mode, setMode] = useState<AwsCredentialMode>(staticAws ? 'static' : 'ambient');
	const [accessKeyId, setAccessKeyId] = useState(staticAws?.accessKeyId ?? '');
	const [secretAccessKey, setSecretAccessKey] = useState(staticAws?.secretAccessKey ?? '');
	const [sessionToken, setSessionToken] = useState(staticAws?.sessionToken ?? '');
	// Static keys can't assume a role; hold it so switching back to Ambient restores it.
	const [droppedRole, setDroppedRole] = useState<AwsAssumeRole | null>(null);
	const assumeRole = aws && 'assumeRole' in aws ? (aws.assumeRole ?? null) : null;

	function saveAmbient(role: AwsAssumeRole | null) {
		// Ambient credentials keep the region, service, and assumed role.
		const implicit = cleanEmpty({ region: aws?.region, serviceName: aws?.serviceName });
		const next = { ...(isRecord(implicit) ? implicit : {}), ...(role ? { assumeRole: role } : {}) };
		const credentials =
			isRecord(props.value) && 'credentials' in props.value ? props.value.credentials : undefined;
		props.onChange?.(
			Object.keys(next).length || credentials
				? ({ aws: next, ...(credentials ? { credentials } : {}) } as CanonicalProviderAuth)
				: null
		);
	}

	function setAmbient() {
		setMode('ambient');
		saveAmbient(assumeRole ?? droppedRole);
		setDroppedRole(null);
	}

	function saveStatic(next: {
		accessKeyId?: string;
		secretAccessKey?: string;
		sessionToken?: string | null;
	}) {
		const merged = {
			accessKeyId,
			secretAccessKey,
			sessionToken: sessionToken || null,
			...next
		};
		setAccessKeyId(merged.accessKeyId ?? '');
		setSecretAccessKey(merged.secretAccessKey ?? '');
		setSessionToken(merged.sessionToken ?? '');
		props.onChange?.({
			aws: {
				accessKeyId: merged.accessKeyId ?? '',
				secretAccessKey: merged.secretAccessKey ?? '',
				region: aws?.region || undefined,
				sessionToken: merged.sessionToken || undefined,
				serviceName: aws?.serviceName || undefined
			}
		});
	}

	return (
		<FieldGroup
			label="AWS credentials"
			tooltip="Use ambient AWS credentials or static access keys for Bedrock signing."
		>
			<div className="credential-row">
				<SegmentedControl<AwsCredentialMode>
					ariaLabel="AWS credentials"
					value={mode}
					options={[
						{ value: 'ambient', label: 'Ambient' },
						{ value: 'static', label: 'Static' }
					]}
					onChange={next => {
						if (next === 'ambient') {
							setAmbient();
							return;
						}
						setMode('static');
						if (assumeRole) setDroppedRole(assumeRole);
						saveStatic({});
					}}
				/>
				{mode === 'static' ? (
					<div className="credential-grid">
						<Field label="Access key ID" missing={!accessKeyId.trim()}>
							<Input
								value={accessKeyId}
								onChange={event => saveStatic({ accessKeyId: event.target.value })}
								placeholder="AKIA..."
							/>
						</Field>
						<Field label="Secret access key" missing={!secretAccessKey.trim()}>
							<SecretInput
								value={secretAccessKey}
								onChange={event => saveStatic({ secretAccessKey: event.target.value })}
							/>
						</Field>
						<Field label="Session token (optional)">
							<Input
								value={sessionToken}
								onChange={event => saveStatic({ sessionToken: event.target.value || null })}
							/>
						</Field>
					</div>
				) : null}
			</div>
			{mode === 'ambient' ? (
				<AssumeRoleSetting value={assumeRole} help={props.help} onChange={saveAmbient} />
			) : droppedRole ? (
				<small>
					Static keys can't assume an IAM role, so the role is removed. Switch back to Ambient to
					restore it.
				</small>
			) : null}
		</FieldGroup>
	);
}

function GcpCredentials(props: {
	value?: ProviderAuth | null;
	onChange?: (auth: CanonicalProviderAuth | null) => void;
}) {
	const gcp = canonicalAuth(props.value, 'gcp')?.gcp ?? null;
	const [credential, setCredential] = useState(() => secretFrom(gcp?.credential, 'default'));
	return (
		<SecretField
			label="Google credentials"
			defaultLabel="Application Default Credentials"
			multiline
			value={credential}
			placeholder={'{\n  "type": "service_account",\n  ...\n}'}
			filePlaceholder="$HOME/.secrets/gcp-sa.json"
			missing={credential.mode === 'default' ? undefined : !credential.value.trim()}
			onChange={next => {
				setCredential(next);
				const config = cleanEmpty({ ...gcp, credential: secretToValue(next) });
				props.onChange?.(
					isRecord(config) && Object.keys(config).length
						? ({ gcp: config } as CanonicalProviderAuth)
						: null
				);
			}}
		/>
	);
}

function AzureCredentials(props: {
	apiKeyError?: string | null;
	auth?: ProviderAuth | null;
	help: SchemaHelp;
	apiKey?: SecretFromFile | string | null;
	onAuthChange?: (auth: CanonicalProviderAuth | null) => void;
	onApiKeyChange: (apiKey: SecretFromFile | string | null) => void;
}) {
	const azure = canonicalAuth(props.auth, 'azure')?.azure ?? null;
	const [draft, setDraft] = useState(() => azureDraftFrom(azure));
	const [key, setKey] = useState(props.apiKey ?? '');
	const [forward, setForward] = useState(isPassthroughAuth(props.auth) ? props.auth : null);
	const [mode, setMode] = useState<AzureCredentialMode>(
		isPassthroughAuth(props.auth) ? 'passthrough' : props.apiKey != null ? 'apiKey' : draft.mode
	);
	function update(next: AzureDraft) {
		setDraft(next);
		props.onAuthChange?.(
			next.mode === 'implicit' && !next.scopes.length
				? null
				: ({ azure: azureDraftToValue(next) } as CanonicalProviderAuth)
		);
	}
	const resetValidation = useResetDrawerValidation();
	function choose(next: AzureCredentialMode) {
		resetValidation();
		if (mode === 'apiKey') setKey(props.apiKey ?? '');
		if (mode === 'passthrough') setForward(isPassthroughAuth(props.auth) ? props.auth : null);
		setMode(next);
		props.onApiKeyChange(next === 'apiKey' ? key : null);
		if (next === 'apiKey') props.onAuthChange?.(null);
		else if (next === 'passthrough') props.onAuthChange?.(forward ?? { passthrough: {} });
		else update({ ...draft, mode: next });
	}
	return (
		<>
			<FieldGroup
				label="Azure credentials"
				className={props.apiKeyError ? 'invalid' : undefined}
				hint={props.apiKeyError ?? undefined}
			>
				<EnumSelector<AzureCredentialMode>
					ariaLabel="Azure credentials"
					value={mode}
					options={[
						{ value: 'implicit', label: 'Default' },
						{ value: 'managedIdentity', label: 'Managed identity' },
						{ value: 'apiKey', label: 'API key' },
						{ value: 'passthrough', label: 'Forward JWT', description: passthroughHelp },
						{ value: 'clientSecret', label: 'Service principal' },
						{ value: 'workloadIdentity', label: 'Workload identity' },
						{ value: 'developerImplicit', label: 'Developer tools' }
					]}
					onChange={choose}
				/>
			</FieldGroup>
			{mode === 'apiKey' ? (
				<ApiKeyInput
					provider="azure"
					allowUnset={false}
					value={props.apiKey}
					onChange={props.onApiKeyChange}
				/>
			) : mode === 'passthrough' ? (
				<PassthroughSettings auth={props.auth} help={props.help} onChange={props.onAuthChange} />
			) : (
				<AzureIdentityFields value={draft} help={props.help} onChange={update} />
			)}
		</>
	);
}

type DatabricksCredentialMode = 'token' | 'servicePrincipal' | 'passthrough';

// Databricks OAuth M2M: a service principal's client ID and secret, exchanged at the workspace.
function databricksTokenUrl(workspace: string) {
	const host = workspace
		.trim()
		.replace(/^https?:\/\//, '')
		.replace(/\/+$/, '');
	return `https://${host}/oidc/v1/token`;
}

// The form edits a token endpoint given as a URL, with a client secret.
function databricksFormFits(cc: unknown) {
	return (
		endpointFits(cc) &&
		!(isRecord(cc) && isRecord(cc.clientAuth) && cc.clientAuth.method === 'privateKeyJwt')
	);
}

// Points the token endpoint at the workspace, keeping the rest of the auth, such as credentials.
function databricksAuth(
	auth: ProviderAuthVariant<'oauthClientCredentials'> | null,
	workspace: string,
	clientAuth?: Record<string, unknown>
): CanonicalProviderAuth {
	return {
		...auth,
		oauthClientCredentials: {
			...(auth?.oauthClientCredentials ?? { scopes: ['ai-gateway'] }),
			host: databricksTokenUrl(workspace),
			path: undefined,
			...(clientAuth ? { clientAuth } : {})
		}
	} as CanonicalProviderAuth;
}

function DatabricksCredentials(props: {
	auth?: ProviderAuth | null;
	workspace: string;
	apiKey?: SecretFromFile | string | null;
	apiKeyError?: string | null;
	help: SchemaHelp;
	onAuthChange?: (auth: CanonicalProviderAuth | null) => void;
	onApiKeyChange: (apiKey: SecretFromFile | string | null) => void;
}) {
	const auth = canonicalAuth(props.auth, 'oauthClientCredentials');
	const cc = auth?.oauthClientCredentials ?? null;
	const clientAuth: Record<string, unknown> = isRecord(cc?.clientAuth) ? cc.clientAuth : {};
	const clientId = typeof clientAuth.clientId === 'string' ? clientAuth.clientId : '';
	const [clientSecret, setClientSecret] = useState(() => secretFrom(clientAuth.clientSecret));
	const [mode, setMode] = useState<DatabricksCredentialMode>(
		isPassthroughAuth(props.auth) ? 'passthrough' : cc ? 'servicePrincipal' : 'token'
	);
	const [token, setToken] = useState(props.apiKey ?? '');
	const [principal, setPrincipal] = useState(auth);
	const [forward, setForward] = useState(isPassthroughAuth(props.auth) ? props.auth : null);

	function setServicePrincipal(next: { clientId?: string; clientSecret?: typeof clientSecret }) {
		const secret = next.clientSecret ?? clientSecret;
		setMode('servicePrincipal');
		setClientSecret(secret);
		props.onApiKeyChange(null);
		props.onAuthChange?.(
			databricksAuth(auth, props.workspace, {
				method: clientAuth.method === 'clientSecretPost' ? 'clientSecretPost' : 'clientSecretBasic',
				clientId: (next.clientId ?? clientId).trim(),
				clientSecret: secretToValue(secret) ?? ''
			})
		);
	}

	const resetValidation = useResetDrawerValidation();
	function choose(next: DatabricksCredentialMode) {
		resetValidation();
		if (next === mode) return;
		if (mode === 'token') setToken(props.apiKey ?? '');
		if (mode === 'servicePrincipal') setPrincipal(auth);
		if (mode === 'passthrough') setForward(isPassthroughAuth(props.auth) ? props.auth : null);
		if (next === 'passthrough') {
			setMode(next);
			props.onApiKeyChange(null);
			props.onAuthChange?.(forward ?? { passthrough: {} });
		} else if (next === 'servicePrincipal') {
			if (principal) {
				setMode(next);
				props.onApiKeyChange(null);
				props.onAuthChange?.(databricksAuth(principal, props.workspace));
			} else setServicePrincipal({});
		} else {
			setMode('token');
			props.onAuthChange?.(null);
			props.onApiKeyChange(token);
		}
	}

	return (
		<FieldGroup
			label="Databricks credentials"
			tooltip="Use a personal access token, a service principal, or the caller’s validated JWT."
			className={props.apiKeyError ? 'invalid' : undefined}
			hint={props.apiKeyError ?? undefined}
		>
			<div className="credential-row">
				{props.onAuthChange ? (
					<SegmentedControl<DatabricksCredentialMode>
						ariaLabel="Databricks credentials"
						value={mode}
						options={[
							{ value: 'token', label: 'Access token' },
							{ value: 'servicePrincipal', label: 'Service principal' },
							{ value: 'passthrough', label: 'Forward JWT' }
						]}
						onChange={choose}
					/>
				) : null}
				{mode === 'passthrough' ? (
					<PassthroughSettings auth={props.auth} help={props.help} onChange={props.onAuthChange} />
				) : mode === 'token' ? (
					<ApiKeyInput provider="databricks" value={props.apiKey} onChange={props.onApiKeyChange} />
				) : (
					<div className="policy-editor-stack compact">
						<Button
							type="link"
							size="small"
							className="docs-link"
							href="https://docs.databricks.com/aws/en/dev-tools/auth/oauth-m2m"
							target="_blank"
							rel="noreferrer"
							icon={<ExternalLink size={14} />}
							iconPosition="end"
						>
							How to set up a Databricks service principal
						</Button>
						<Field
							label="Client ID"
							missing={!clientId.trim()}
							tooltip={props.help.field('RawDefaultClientSecretBasicAuth', 'clientId')}
							hint="The service principal's application ID, a UUID."
						>
							<Input
								value={clientId}
								onChange={event => setServicePrincipal({ clientId: event.target.value })}
								placeholder="00000000-0000-0000-0000-000000000000"
								autoComplete="off"
							/>
						</Field>
						<SecretField
							label="Client secret"
							tooltip={props.help.field('RawDefaultClientSecretBasicAuth', 'clientSecret')}
							hint="An OAuth secret generated for the service principal."
							value={clientSecret}
							missing={!clientSecret.value.trim()}
							filePlaceholder="/etc/agentgateway/databricks-secret"
							onChange={secret => setServicePrincipal({ clientSecret: secret })}
						/>
					</div>
				)}
			</div>
		</FieldGroup>
	);
}

type KeyCredentialMode = 'apiKey' | 'passthrough' | 'none' | 'copilot';

const passthroughHelp =
	"When a JWT policy validates the client's JWT at the Gateway, passes that JWT on to the provider instead of removing it.";

function KeyOrPassthroughCredentials(props: {
	provider: ProviderName;
	auth?: ProviderAuth | null;
	apiKey?: SecretFromFile | string | null;
	apiKeyError?: string | null;
	help: SchemaHelp;
	onAuthChange?: (auth: CanonicalProviderAuth | null) => void;
	onApiKeyChange: (apiKey: SecretFromFile | string | null) => void;
}) {
	const copilot = props.provider === 'copilot';
	const ollama = props.provider === 'ollama';
	const [mode, setMode] = useState<KeyCredentialMode>(() =>
		isPassthroughAuth(props.auth)
			? 'passthrough'
			: props.apiKey != null
				? 'apiKey'
				: copilot
					? 'copilot'
					: ollama
						? 'none'
						: 'apiKey'
	);
	const [key, setKey] = useState(props.apiKey ?? '');
	const [forward, setForward] = useState(isPassthroughAuth(props.auth) ? props.auth : null);
	const options: Array<{ value: KeyCredentialMode; label: string }> = [];
	if (ollama) options.push({ value: 'none', label: 'No authentication' });
	if (copilot) options.push({ value: 'copilot', label: 'Built-in Copilot' });
	options.push({ value: 'apiKey', label: 'API key' });
	if (providersWithPassthrough.has(props.provider))
		options.push({ value: 'passthrough', label: 'Forward JWT' });
	const resetValidation = useResetDrawerValidation();
	function choose(next: KeyCredentialMode) {
		resetValidation();
		if (mode === 'apiKey') setKey(props.apiKey ?? '');
		if (mode === 'passthrough') setForward(isPassthroughAuth(props.auth) ? props.auth : null);
		setMode(next);
		props.onApiKeyChange(next === 'apiKey' ? key : null);
		props.onAuthChange?.(next === 'passthrough' ? (forward ?? { passthrough: {} }) : null);
	}
	return (
		<FieldGroup
			label="Credentials"
			tooltip={
				mode === 'passthrough'
					? passthroughHelp
					: props.help.field<LlmParams>('LocalLLMParams', 'apiKey')
			}
			className={props.apiKeyError ? 'invalid' : undefined}
			hint={props.apiKeyError ?? undefined}
		>
			<div className="credential-row">
				{props.onAuthChange && options.length > 1 ? (
					<SegmentedControl<KeyCredentialMode>
						ariaLabel="Credentials"
						value={mode}
						options={options}
						onChange={choose}
					/>
				) : null}
				{mode === 'passthrough' ? (
					<PassthroughSettings auth={props.auth} help={props.help} onChange={props.onAuthChange} />
				) : mode === 'apiKey' ? (
					<ApiKeyInput
						provider={props.provider}
						allowUnset={!ollama && !copilot}
						value={props.apiKey}
						onChange={props.onApiKeyChange}
					/>
				) : null}
			</div>
		</FieldGroup>
	);
}

export function PassthroughSettings(props: {
	auth?: ProviderAuth | null;
	help: SchemaHelp;
	onChange?: (auth: CanonicalProviderAuth | null) => void;
}) {
	const value =
		isPassthroughAuth(props.auth) && isRecord(props.auth.passthrough) ? props.auth.passthrough : {};
	const valueKey = JSON.stringify(value);
	const [draft, setDraft] = useState(() => passthroughDraftFromValue(value));
	const [seenKey, setSeenKey] = useState(valueKey);
	// Resync on external edits; skip when the value is just our own draft echoed back.
	if (valueKey !== seenKey) {
		setSeenKey(valueKey);
		if (valueKey !== JSON.stringify(passthroughDraftToValue(draft))) {
			setDraft(passthroughDraftFromValue(value));
		}
	}
	return (
		<PassthroughFields
			value={draft}
			help={props.help}
			onChange={next => {
				setDraft(next);
				// Keep sibling fields like `credentials`.
				props.onChange?.({
					...(isPassthroughAuth(props.auth) ? props.auth : {}),
					passthrough: passthroughDraftToValue(next)
				} as CanonicalProviderAuth);
			}}
		/>
	);
}

export function isPassthroughAuth(
	auth: ProviderAuth | null | undefined
): auth is Extract<CanonicalProviderAuth, { passthrough: unknown }> {
	return typeof auth === 'object' && auth !== null && 'passthrough' in auth;
}

type ApiKeyMode = 'unset' | 'env' | 'key' | 'file';

const apiKeySources: SourceOption<Exclude<ApiKeyMode, 'unset'>>[] = [
	{
		value: 'key',
		label: 'Value',
		description: 'Enter the key',
		icon: <KeyRound size={14} />,
		placeholder: 'sk-...',
		secret: true
	},
	{
		value: 'env',
		label: 'Env',
		description: 'Read from an environment variable',
		icon: <Variable size={14} />,
		placeholder: 'Environment variable name'
	},
	{
		value: 'file',
		label: 'File',
		description: 'Read from a file',
		icon: <FileText size={14} />,
		placeholder: '$HOME/.secrets/provider'
	}
];

const noApiKey: SourceOption<ApiKeyMode> = {
	value: 'unset',
	label: 'None',
	description: 'No API key',
	icon: <Ban size={14} />,
	placeholder: 'No API key',
	empty: true
};

function ApiKeyInput(props: {
	provider: ProviderName;
	allowUnset?: boolean;
	value: string | SecretFromFile | null | undefined;
	onChange: (value: string | SecretFromFile | null) => void;
}) {
	const envVars = useRuntimeInfo().data?.modelHints?.apiKeyEnvVars;
	const { preferred, options } = providerKeyOptions(props.provider, envVars);
	const mode = props.allowUnset === false && props.value == null ? 'key' : apiKeyMode(props.value);
	return (
		<SourcedInput<ApiKeyMode>
			ariaLabel="API key"
			source={mode}
			options={props.allowUnset === false ? apiKeySources : [...apiKeySources, noApiKey]}
			suggestions={mode === 'env' ? options : undefined}
			value={apiKeyInputValue(props.value, mode)}
			onSourceChange={next =>
				props.onChange(apiKeyFromInput(next === 'env' ? (preferred ?? '') : '', next))
			}
			onChange={value => props.onChange(apiKeyFromInput(value, mode))}
		/>
	);
}

function apiKeyMode(value: string | SecretFromFile | null | undefined): ApiKeyMode {
	if (typeof value === 'object' && value && 'file' in value) return 'file';
	if (typeof value === 'string' && value.startsWith('$')) return 'env';
	if (typeof value === 'string') return 'key';
	return 'unset';
}

function apiKeyInputValue(value: string | SecretFromFile | null | undefined, mode: ApiKeyMode) {
	if (!value) return '';
	if (mode === 'file' && typeof value === 'object' && 'file' in value) return value.file;
	if (mode === 'env' && typeof value === 'string')
		return value.startsWith('$') ? value.slice(1) : value;
	if (mode === 'key' && typeof value === 'string') return value;
	return '';
}

function apiKeyFromInput(value: string, mode: ApiKeyMode): string | SecretFromFile | null {
	const trimmed = value.trim();
	if (mode === 'unset') return null;
	if (mode === 'file') return { file: trimmed };
	if (mode === 'env') return trimmed.startsWith('$') ? trimmed : `$${trimmed}`;
	return value;
}
