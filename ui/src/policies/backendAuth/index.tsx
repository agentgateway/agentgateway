import {
	ArrowLeftRight,
	Ban,
	FileCode2,
	FileSignature,
	IdCard,
	KeyRound,
	Network,
	ShieldCheck
} from 'lucide-react';
import { type ReactNode, useState } from 'react';

import azureIcon from '@/assets/providers/azure.svg';
import bedrockIcon from '@/assets/providers/bedrock.svg';
import copilotIcon from '@/assets/providers/copilot.svg';
import googleCloudIcon from '@/assets/providers/googlecloud.svg';
import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector, type EnumSelectorOption } from '@/components/EnumSelector';
import { FieldGroup, StatusBanner, useResetDrawerValidation } from '@/components/Primitives';
import { ProviderOptionIcon } from '@/components/ProviderIcon';
import { parseSchemaYamlEditorValue, SchemaYamlEditor } from '@/components/SchemaYamlEditor';
import type { BackendAuth } from '@/gateway-config';
import { AwsFields, awsDraftFrom, awsDraftToValue } from '@/policies/backendAuth/aws';
import { AzureFields, azureDraftFrom, azureDraftToValue } from '@/policies/backendAuth/azure';
import {
	CrossAppAccessFields,
	crossAppAccessDraftFrom,
	crossAppAccessDraftToValue
} from '@/policies/backendAuth/crossAppAccess';
import { GcpFields, gcpDraftFrom, gcpDraftToValue } from '@/policies/backendAuth/gcp';
import {
	JwtSignFields,
	jwtSignDraftFrom,
	jwtSignDraftToValue
} from '@/policies/backendAuth/jwtSign';
import { KeyFields, keyDraftFrom, keyDraftToValue } from '@/policies/backendAuth/key';
import { endpointFits } from '@/policies/backendAuth/oauth';
import {
	OAuthClientCredentialsFields,
	oauthClientCredentialsDraftFrom,
	oauthClientCredentialsDraftToValue
} from '@/policies/backendAuth/oauthClientCredentials';
import {
	OAuthTokenExchangeFields,
	oauthTokenExchangeDraftFrom,
	oauthTokenExchangeDraftToValue
} from '@/policies/backendAuth/oauthTokenExchange';
import {
	PassthroughFields,
	passthroughDraftFromValue,
	passthroughDraftToValue
} from '@/policies/backendAuth/passthrough';
import { isRecord, toYamlText } from '@/policies/policyUtils';
import { plainDescription, type SchemaHelp } from '@/schemaHelp';

// Each structured method: how to read its draft from the method's value, write
// it back, and edit it.
const methods = {
	passthrough: {
		from: (value: unknown) => passthroughDraftFromValue(isRecord(value) ? value : {}),
		to: (draft: ReturnType<typeof passthroughDraftFromValue>) => ({
			passthrough: passthroughDraftToValue(draft)
		}),
		Fields: PassthroughFields
	},
	key: {
		from: keyDraftFrom,
		to: (draft: ReturnType<typeof keyDraftFrom>) => ({ key: keyDraftToValue(draft) }),
		Fields: KeyFields
	},
	gcp: {
		from: gcpDraftFrom,
		to: (draft: ReturnType<typeof gcpDraftFrom>) => ({ gcp: gcpDraftToValue(draft) }),
		Fields: GcpFields
	},
	aws: {
		from: awsDraftFrom,
		to: (draft: ReturnType<typeof awsDraftFrom>) => ({ aws: awsDraftToValue(draft) }),
		Fields: AwsFields
	},
	azure: {
		from: azureDraftFrom,
		to: (draft: ReturnType<typeof azureDraftFrom>) => ({ azure: azureDraftToValue(draft) }),
		Fields: AzureFields
	},
	jwtSign: {
		from: jwtSignDraftFrom,
		to: (draft: ReturnType<typeof jwtSignDraftFrom>) => ({ jwtSign: jwtSignDraftToValue(draft) }),
		Fields: JwtSignFields
	},
	oauthTokenExchange: {
		from: oauthTokenExchangeDraftFrom,
		to: (draft: ReturnType<typeof oauthTokenExchangeDraftFrom>) => ({
			oauthTokenExchange: oauthTokenExchangeDraftToValue(draft)
		}),
		Fields: OAuthTokenExchangeFields
	},
	oauthClientCredentials: {
		from: oauthClientCredentialsDraftFrom,
		to: (draft: ReturnType<typeof oauthClientCredentialsDraftFrom>) => ({
			oauthClientCredentials: oauthClientCredentialsDraftToValue(draft)
		}),
		Fields: OAuthClientCredentialsFields
	},
	crossAppAccess: {
		from: crossAppAccessDraftFrom,
		to: (draft: ReturnType<typeof crossAppAccessDraftFrom>) => ({
			crossAppAccess: crossAppAccessDraftToValue(draft)
		}),
		Fields: CrossAppAccessFields
	},
	copilot: {
		from: () => null,
		to: () => 'copilot',
		Fields: () => null
	}
};

type Method = keyof typeof methods;

// Methods whose schema definition describes them more fully than the BackendAuth variant.
const methodDefinitions = {
	jwtSign: 'JwtSignAuth',
	oauthTokenExchange: 'OAuthTokenExchangeAuth',
	oauthClientCredentials: 'OAuthClientCredentialsAuth',
	crossAppAccess: 'CrossAppAccessAuth'
};

// Methods the form shows only some configurations of; the rest open as raw YAML.
const fits: Partial<Record<Method, (value: unknown) => boolean>> = {
	oauthTokenExchange: endpointFits,
	oauthClientCredentials: endpointFits,
	crossAppAccess: value =>
		!isRecord(value) ||
		(endpointFits(value.identityProvider) && endpointFits(value.resourceAuthorizationServer))
};
export type AuthKind = Method | 'raw' | 'none';
type Drafts = { [M in Method]: ReturnType<(typeof methods)[M]['from']> };

export const backendAuthOptions: Array<
	Omit<EnumSelectorOption<AuthKind>, 'description'> & { description?: string }
> = [
	{
		value: 'passthrough',
		label: 'Passthrough',
		icon: <ShieldCheck size={16} />
	},
	{
		value: 'key',
		label: 'API key',
		icon: <KeyRound size={16} />
	},
	{
		value: 'gcp',
		label: 'Google Cloud',
		icon: <ProviderOptionIcon src={googleCloudIcon} />
	},
	{
		value: 'aws',
		label: 'AWS',
		icon: <ProviderOptionIcon src={bedrockIcon} />
	},
	{
		value: 'azure',
		label: 'Azure',
		icon: <ProviderOptionIcon src={azureIcon} />
	},
	{
		value: 'jwtSign',
		label: 'JWT signing',
		icon: <FileSignature size={16} />
	},
	{
		value: 'oauthTokenExchange',
		label: 'OAuth token exchange',
		icon: <ArrowLeftRight size={16} />
	},
	{
		value: 'oauthClientCredentials',
		label: 'OAuth client credentials',
		icon: <IdCard size={16} />
	},
	{
		value: 'crossAppAccess',
		label: 'Cross-app access',
		icon: <Network size={16} />
	},
	{
		value: 'copilot',
		label: 'GitHub Copilot',
		icon: <ProviderOptionIcon src={copilotIcon} mono />
	},
	{
		value: 'raw',
		label: 'Raw YAML',
		description:
			'Edit the policy YAML directly, with schema autocompletion. For settings the form does not show, such as additional credentials.',
		icon: <FileCode2 size={16} />
	}
];

const noneOption: Omit<EnumSelectorOption<AuthKind>, 'description'> & { description?: string } = {
	value: 'none',
	label: 'None',
	description: 'Send requests without credentials.',
	icon: <Ban size={16} />
};

export function backendAuthLabel(kind: AuthKind) {
	return backendAuthOptions.find(option => option.value === kind)?.label ?? noneOption.label;
}

export function BackendAuthPolicyEditor(props: {
	formId?: string;
	backendAuth: BackendAuth | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (value: BackendAuth) => void;
}) {
	const [draft, setDraft] = useState(() => backendAuthDraft(props.backendAuth));
	const [error, setError] = useState<string | null>(null);
	const merged = useMergedEdits(props.backendAuth, backendAuthDraftValue(draft));

	function save() {
		if (draft.kind !== 'raw') {
			props.onSave(merged.value as BackendAuth);
			return;
		}
		try {
			setError(null);
			const parsed = parseSchemaYamlEditorValue(draft.yamlText);
			if (isEmptyValue(parsed)) {
				setError('Backend auth cannot be empty.');
				return;
			}
			props.onSave(parsed as BackendAuth);
		} catch (err) {
			setError(err instanceof Error ? err.message : 'Invalid YAML');
		}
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
			{draft.kind === 'raw' ? null : <LostFieldsWarning lost={merged.lost} />}
			<BackendAuthFields
				draft={draft}
				help={props.help}
				error={error}
				onSaveRaw={save}
				onChange={next => {
					setDraft(next);
					setError(null);
					// The YAML is the whole value, so it replaces the original.
					if (next.kind === 'raw' && next.yamlText !== draft.yamlText) {
						const parsed = parseOrUndefined(next.yamlText);
						if (parsed !== undefined) merged.reset(parsed);
					}
				}}
			/>
		</form>
	);
}

export type BackendAuthDraft = { kind: AuthKind; drafts: Drafts; yamlText: string };

// With `optional`, an unset value opens on "None" rather than passthrough.
export function backendAuthDraft(value: unknown, optional?: boolean): BackendAuthDraft {
	return {
		kind: optional && (value === null || value === undefined) ? 'none' : backendAuthKind(value),
		drafts: draftsFrom(value),
		yamlText: initialYamlText(value)
	};
}

// The configured value; undefined for "None" or YAML that does not parse.
export function backendAuthDraftValue(draft: BackendAuthDraft): unknown {
	if (draft.kind === 'none') return undefined;
	if (draft.kind === 'raw') return parseOrUndefined(draft.yamlText);
	return authValue(draft.kind, draft.drafts);
}

// The method picker and the chosen method's fields. `methods` lists the methods offered, in
// order, and may include "none"; the current method is always offered.
export function BackendAuthFields(props: {
	draft: BackendAuthDraft;
	help: SchemaHelp;
	methods?: AuthKind[];
	standardLabel?: string;
	error?: string | null;
	onSaveRaw?: () => void;
	onChange: (draft: BackendAuthDraft) => void;
}) {
	const { kind, drafts, yamlText } = props.draft;
	const resetValidation = useResetDrawerValidation();
	// Validates against the canonical BackendAuth schema, which flags the legacy
	// `key: <string|{file}>` shorthand the gateway still accepts.
	const schema = props.help.node(['$defs', 'BackendAuth']);
	const all = [
		props.standardLabel
			? {
					...noneOption,
					label: props.standardLabel,
					icon: undefined,
					description: 'Use the provider’s usual credentials.'
				}
			: noneOption,
		...backendAuthOptions
	];
	const offered = props.methods
		? props.methods
				.concat(props.methods.includes(kind) ? [] : [kind])
				.flatMap(method => all.filter(option => option.value === method))
		: backendAuthOptions;
	const options = offered.map(option => ({
		...option,
		description:
			option.description ??
			firstSentence(
				option.value in methodDefinitions
					? plainDescription(
							props.help.definition(
								methodDefinitions[option.value as keyof typeof methodDefinitions]
							) ?? ''
						)
					: props.help.variant('BackendAuth', option.value)
			)
	}));
	return (
		<>
			<FieldGroup
				label="Auth method"
				tooltip={props.help.definition(
					'BackendAuth',
					'Select how the gateway authenticates to the backend.'
				)}
				hint={
					kind === 'copilot' ? firstSentence(props.help.variant('BackendAuth', kind)) : undefined
				}
			>
				<EnumSelector
					ariaLabel="Auth method"
					value={kind}
					options={options}
					onChange={next => {
						if (next !== kind) resetValidation();
						props.onChange({ ...props.draft, kind: next });
					}}
				/>
			</FieldGroup>

			{kind === 'none' ? null : kind === 'raw' ? (
				<>
					{props.error ? (
						<StatusBanner state="bad" title="Invalid YAML">
							{props.error}
						</StatusBanner>
					) : null}
					<FieldGroup label="Backend auth YAML">
						<SchemaYamlEditor
							path="agentgateway-policy-backend-auth-raw.yaml"
							schema={schema ?? {}}
							showLineNumbers={false}
							invalid={Boolean(props.error)}
							value={yamlText}
							onChange={value => props.onChange({ ...props.draft, yamlText: value })}
							onSave={props.onSaveRaw}
						/>
					</FieldGroup>
				</>
			) : (
				<MethodFields
					kind={kind}
					drafts={drafts}
					help={props.help}
					onChange={next => props.onChange({ ...props.draft, drafts: { ...drafts, [kind]: next } })}
				/>
			)}
		</>
	);
}

function MethodFields<M extends Method>(props: {
	kind: M;
	drafts: Drafts;
	help: SchemaHelp;
	onChange: (next: Drafts[M]) => void;
}) {
	const Fields = methods[props.kind].Fields as (props: {
		value: Drafts[M];
		help: SchemaHelp;
		onChange: (next: Drafts[M]) => void;
	}) => ReactNode;
	return <Fields value={props.drafts[props.kind]} help={props.help} onChange={props.onChange} />;
}

// The method a value configures: the string `copilot`, or the object's one key
// besides the shared `credentials`.
function methodOf(value: unknown): string | undefined {
	if (value === 'copilot') return 'copilot';
	if (!isRecord(value)) return undefined;
	return Object.keys(value).find(key => key !== 'credentials');
}

// A new policy opens on passthrough; a method without a form opens as raw YAML.
export function backendAuthKind(value: unknown): AuthKind {
	if (value === null || value === undefined) return 'passthrough';
	const method = methodOf(value);
	if (!method || !(method in methods)) return 'raw';
	const formFits = fits[method as Method];
	return !formFits || formFits(isRecord(value) ? value[method] : undefined)
		? (method as Method)
		: 'raw';
}

function draftsFrom(value: unknown): Drafts {
	const method = methodOf(value);
	const own = (name: Method) => (method === name && isRecord(value) ? value[name] : undefined);
	return {
		passthrough: methods.passthrough.from(own('passthrough')),
		key: methods.key.from(own('key')),
		gcp: methods.gcp.from(own('gcp')),
		aws: methods.aws.from(own('aws')),
		azure: methods.azure.from(own('azure')),
		jwtSign: methods.jwtSign.from(own('jwtSign')),
		oauthTokenExchange: methods.oauthTokenExchange.from(own('oauthTokenExchange')),
		oauthClientCredentials: methods.oauthClientCredentials.from(own('oauthClientCredentials')),
		crossAppAccess: methods.crossAppAccess.from(own('crossAppAccess')),
		copilot: methods.copilot.from()
	};
}

function authValue(kind: Method, drafts: Drafts): unknown {
	const method = methods[kind] as { to: (draft: unknown) => unknown };
	return method.to(drafts[kind]);
}

function firstSentence(text: string | undefined) {
	return text?.match(/^.*?\.(?=\s|$)/)?.[0] ?? text;
}

function isEmptyValue(value: unknown): boolean {
	return !value || (typeof value === 'object' && Object.keys(value).length === 0);
}

function initialYamlText(value: unknown) {
	return isEmptyValue(value) ? '' : toYamlText(value);
}

function parseOrUndefined(text: string) {
	try {
		return parseSchemaYamlEditorValue(text);
	} catch {
		return undefined;
	}
}
