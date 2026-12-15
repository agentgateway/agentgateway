import { Button, Input } from 'antd';
import { ExternalLink, FileText, KeyRound, Variable } from 'lucide-react';
import { useEffect, useState } from 'react';

import { CloudRegionCombobox } from '@/components/CloudRegionCombobox';
import { UnsupportedInForm } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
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
import { CustomFormats } from '@/pages/models/CustomFormats';
import { AssumeRoleSetting } from '@/policies/backendAuth/AssumeRoleSetting';
import { SecretField, secretFrom, secretToValue } from '@/policies/backendAuth/common';
import { endpointFits } from '@/policies/backendAuth/oauth';
import {
	PassthroughFields,
	passthroughDraftFromValue,
	passthroughDraftToValue
} from '@/policies/backendAuth/passthrough';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import { canonicalProviderName } from '@/providerName';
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
	onAuthChange?: (auth: CanonicalProviderAuth | null) => void;
}) {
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
		props.onAuthChange?.(null);
		props.onProviderChange(
			nextProvider === 'custom' ? { custom: { formats: [{ type: 'completions' }] } } : nextProvider,
			{
				...(props.params ?? {}),
				apiKey: providersWithoutApiKey.has(nextProvider) ? null : '',
				...(nextProvider === 'azure' ? { azureResourceType: 'openAI' } : {})
			}
		);
	}

	useEffect(() => {
		if (provider === 'azure' && !props.params?.azureResourceType) {
			props.onParamsChange({ ...(props.params ?? {}), azureResourceType: 'openAI' });
		}
	}, [props.onParamsChange, props.params, provider]);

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
					{(provider === 'bedrock' || provider === 'vertex') && isPassthroughAuth(props.auth) ? (
						<UnsupportedInForm supports="ambient or static cloud credentials" />
					) : provider === 'bedrock' ? (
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
							onAuthChange={props.onAuthChange}
							onApiKeyChange={apiKey => patchParams({ apiKey })}
						/>
					) : (
						<KeyOrPassthroughCredentials
							key={provider}
							providerAllowsPassthrough={providersWithPassthrough.has(provider)}
							auth={props.auth}
							apiKey={props.params?.apiKey}
							apiKeyError={props.apiKeyError}
							help={props.help}
							onAuthChange={props.onAuthChange}
							onApiKeyChange={apiKey => patchParams({ apiKey })}
						/>
					)}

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
									if (auth && databricksFormFits(auth.oauthClientCredentials)) {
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
	'bedrock',
	'vertex',
	'azure',
	'ollama',
	'custom'
]);

const providersWithPassthrough = new Set<ProviderName>(['azure', 'custom', 'ollama']);

type AwsCredentialMode = 'ambient' | 'static';
type GcpCredentialMode = 'ambient' | 'file';
type AzureCredentialMode = 'default' | 'managedIdentity' | 'apiKey' | 'passthrough';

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
				region: aws?.region ?? null,
				sessionToken: merged.sessionToken || null,
				serviceName: aws?.serviceName ?? null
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
						<Input
							value={accessKeyId}
							onChange={event => saveStatic({ accessKeyId: event.target.value })}
							placeholder="AWS access key ID"
						/>
						<SecretInput
							value={secretAccessKey}
							onChange={event => saveStatic({ secretAccessKey: event.target.value })}
							placeholder="AWS secret access key"
						/>
						<Input
							value={sessionToken}
							onChange={event => saveStatic({ sessionToken: event.target.value || null })}
							placeholder="Session token (optional)"
						/>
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
	const file =
		gcp &&
		'credential' in gcp &&
		typeof gcp.credential === 'object' &&
		gcp.credential &&
		'file' in gcp.credential
			? gcp.credential.file
			: '';
	const [mode, setMode] = useState<GcpCredentialMode>(file ? 'file' : 'ambient');
	if (gcp?.credential && !file) {
		return <UnsupportedInForm supports="Google credentials from ADC or a file" />;
	}

	// Keeps the token type and audience, which the form does not show.
	function setCredential(credential: { file: string } | null) {
		const next = cleanEmpty({ ...gcp, credential });
		props.onChange?.(
			isRecord(next) && Object.keys(next).length ? ({ gcp: next } as CanonicalProviderAuth) : null
		);
	}

	function setFile(path: string) {
		setCredential(path.trim() ? { file: path } : null);
	}

	return (
		<FieldGroup
			label="Google credentials"
			tooltip="Use Application Default Credentials or a service account JSON file for Vertex."
		>
			<div className="credential-row">
				<SegmentedControl<GcpCredentialMode>
					ariaLabel="Google credentials"
					value={mode}
					options={[
						{ value: 'ambient', label: 'ADC' },
						{ value: 'file', label: 'File' }
					]}
					onChange={next => {
						setMode(next);
						if (next === 'ambient') setCredential(null);
						else setFile(file);
					}}
				/>
				{mode === 'file' ? (
					<Input
						value={file}
						onChange={event => setFile(event.target.value)}
						placeholder="$HOME/.secrets/gcp-sa.json"
					/>
				) : null}
			</div>
		</FieldGroup>
	);
}

function AzureCredentials(props: {
	auth?: ProviderAuth | null;
	help: SchemaHelp;
	apiKey?: SecretFromFile | string | null;
	onAuthChange?: (auth: CanonicalProviderAuth | null) => void;
	onApiKeyChange: (apiKey: SecretFromFile | string | null) => void;
}) {
	const azure = canonicalAuth(props.auth, 'azure')?.azure ?? null;
	const managed =
		azure &&
		'explicitConfig' in azure &&
		typeof azure.explicitConfig === 'object' &&
		azure.explicitConfig !== null &&
		'managedIdentity' in azure.explicitConfig
			? azure.explicitConfig.managedIdentity
			: null;
	const [mode, setMode] = useState<AzureCredentialMode>(
		isPassthroughAuth(props.auth)
			? 'passthrough'
			: props.apiKey
				? 'apiKey'
				: managed
					? 'managedIdentity'
					: 'default'
	);
	const [clientId, setClientId] = useState(azureManagedIdentityClientId(managed));
	if (azure && ('developerImplicit' in azure || ('explicitConfig' in azure && !managed))) {
		return (
			<UnsupportedInForm supports="default, managed identity, and API key Azure credentials" />
		);
	}

	function setDefault() {
		setMode('default');
		props.onApiKeyChange(null);
		props.onAuthChange?.(null);
	}

	function setManaged(nextClientId = clientId) {
		setMode('managedIdentity');
		setClientId(nextClientId);
		props.onApiKeyChange(null);
		props.onAuthChange?.({
			azure: {
				explicitConfig: {
					managedIdentity: {
						userAssignedIdentity: nextClientId.trim() ? { clientId: nextClientId.trim() } : null
					}
				}
			}
		});
	}

	function setApiKeyMode() {
		setMode('apiKey');
		props.onAuthChange?.(null);
		if (!props.apiKey) props.onApiKeyChange('');
	}

	function setPassthrough() {
		setMode('passthrough');
		props.onApiKeyChange(null);
		props.onAuthChange?.({ passthrough: {} });
	}

	return (
		<FieldGroup
			label="Azure credentials"
			tooltip={
				mode === 'passthrough'
					? passthroughHelp
					: 'Use Azure default credentials, managed identity, or an Azure API key.'
			}
		>
			<div className="credential-row">
				<SegmentedControl<AzureCredentialMode>
					ariaLabel="Azure credentials"
					value={mode}
					options={[
						{ value: 'default', label: 'Default' },
						{ value: 'managedIdentity', label: 'Managed' },
						{ value: 'apiKey', label: 'API key' },
						{ value: 'passthrough', label: 'Forward JWT' }
					]}
					onChange={next =>
						next === 'default'
							? setDefault()
							: next === 'apiKey'
								? setApiKeyMode()
								: next === 'passthrough'
									? setPassthrough()
									: setManaged()
					}
				/>
				{mode === 'managedIdentity' ? (
					<Input
						value={clientId}
						onChange={event => setManaged(event.target.value)}
						placeholder="Client ID (optional)"
					/>
				) : mode === 'apiKey' ? (
					<ApiKeyInput value={props.apiKey} onChange={props.onApiKeyChange} />
				) : mode === 'passthrough' ? (
					<PassthroughSettings auth={props.auth} help={props.help} onChange={props.onAuthChange} />
				) : null}
			</div>
		</FieldGroup>
	);
}

type DatabricksCredentialMode = 'token' | 'servicePrincipal';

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
	const [mode, setMode] = useState<DatabricksCredentialMode>(cc ? 'servicePrincipal' : 'token');
	if ((props.auth && !cc) || (cc && !databricksFormFits(cc))) {
		return <UnsupportedInForm supports="personal access token and service principal credentials" />;
	}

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

	function choose(next: DatabricksCredentialMode) {
		if (next === mode) return;
		if (next === 'servicePrincipal') {
			setServicePrincipal({});
		} else {
			setMode('token');
			props.onAuthChange?.(null);
			props.onApiKeyChange('');
		}
	}

	return (
		<FieldGroup
			label="Databricks credentials"
			tooltip="Use a personal access token, or a service principal's OAuth client ID and secret."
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
							{ value: 'servicePrincipal', label: 'Service principal' }
						]}
						onChange={choose}
					/>
				) : null}
				{mode === 'token' ? (
					<ApiKeyInput value={props.apiKey} onChange={props.onApiKeyChange} />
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

type KeyCredentialMode = 'apiKey' | 'passthrough';

const passthroughHelp =
	"When a JWT policy validates the client's JWT at the Gateway, passes that JWT on to the provider instead of removing it.";

function KeyOrPassthroughCredentials(props: {
	providerAllowsPassthrough: boolean;
	auth?: ProviderAuth | null;
	apiKey?: SecretFromFile | string | null;
	apiKeyError?: string | null;
	help: SchemaHelp;
	onAuthChange?: (auth: CanonicalProviderAuth | null) => void;
	onApiKeyChange: (apiKey: SecretFromFile | string | null) => void;
}) {
	const mode: KeyCredentialMode = isPassthroughAuth(props.auth) ? 'passthrough' : 'apiKey';
	const [loadedWithPassthrough] = useState(() => isPassthroughAuth(props.auth));
	const allowPassthrough = props.providerAllowsPassthrough || loadedWithPassthrough;

	function choose(next: KeyCredentialMode) {
		if (next === mode) return;
		if (next === 'passthrough') {
			props.onApiKeyChange(null);
			props.onAuthChange?.({ passthrough: {} });
		} else {
			props.onAuthChange?.(null);
			props.onApiKeyChange(null);
		}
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
				{props.onAuthChange && allowPassthrough ? (
					<SegmentedControl<KeyCredentialMode>
						ariaLabel="Credentials"
						value={mode}
						options={[
							{ value: 'apiKey', label: 'API key' },
							{ value: 'passthrough', label: 'Forward JWT' }
						]}
						onChange={choose}
					/>
				) : null}
				{mode === 'passthrough' ? (
					<PassthroughSettings auth={props.auth} help={props.help} onChange={props.onAuthChange} />
				) : (
					<ApiKeyInput value={props.apiKey} onChange={props.onApiKeyChange} />
				)}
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
		placeholder: 'OPENAI_API_KEY'
	},
	{
		value: 'file',
		label: 'File',
		description: 'Read from a file',
		icon: <FileText size={14} />,
		placeholder: '$HOME/.secrets/provider'
	}
];

function ApiKeyInput(props: {
	value: string | SecretFromFile | null | undefined;
	onChange: (value: string | SecretFromFile | null) => void;
}) {
	const [mode, setMode] = useState<ApiKeyMode>(() => apiKeyMode(props.value));

	useEffect(() => {
		setMode(apiKeyMode(props.value));
	}, [props.value]);

	function choose(next: ApiKeyMode) {
		setMode(next);
		props.onChange(next === 'unset' ? null : apiKeyFromInput('', next));
	}

	if (mode === 'unset') {
		return (
			<div className="api-key-input-simple">
				<span className="api-key-unset-copy">No API key is sent to the provider.</span>
				<Button type="link" size="small" onClick={() => choose('key')}>
					Add an API key
				</Button>
			</div>
		);
	}

	return (
		<div className="api-key-input-simple">
			<SourcedInput
				ariaLabel="API key"
				source={mode}
				options={apiKeySources}
				value={apiKeyInputValue(props.value, mode)}
				onSourceChange={choose}
				onChange={value => props.onChange(apiKeyFromInput(value, mode))}
			/>
			<div className="api-key-links">
				<Button type="link" size="small" onClick={() => choose('unset')}>
					No API key
				</Button>
			</div>
		</div>
	);
}

function azureManagedIdentityClientId(value: unknown) {
	if (!value || typeof value !== 'object' || !('userAssignedIdentity' in value)) return '';
	const identity = value.userAssignedIdentity;
	if (!identity || typeof identity !== 'object' || !('clientId' in identity)) return '';
	return typeof identity.clientId === 'string' ? identity.clientId : '';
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
