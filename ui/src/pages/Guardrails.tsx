import { useBlocker } from '@tanstack/react-router';
import { Button, Checkbox, Collapse, Input, Tag } from 'antd';
import { Braces, ListChecks, Pencil, Plus, Save, ShieldCheck, Trash2 } from 'lucide-react';
import { useMemo, useState } from 'react';

import azureIcon from '@/assets/providers/azure.svg';
import bedrockIcon from '@/assets/providers/bedrock.svg';
import googleCloudIcon from '@/assets/providers/googlecloud.svg';
import openAiIcon from '@/assets/providers/openai.svg';
import { CloudRegionCombobox } from '@/components/CloudRegionCombobox';
import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { UnsupportedInForm, useMergedEdits, useRowKeys } from '@/components/EditorContracts';
import { EnumSelector, type EnumSelectorOption } from '@/components/EnumSelector';
import {
	ConfirmDialog,
	Drawer,
	DrawerSaveButton,
	Field,
	FieldGroup,
	PageHeader,
	Panel,
	StatusBanner,
	YamlBlock
} from '@/components/Primitives';
import { ProviderOptionIcon } from '@/components/ProviderIcon';
import { setLlmGuardrails } from '@/config';
import { useStickyQueryParam } from '@/drawerRouteState';
import type {
	AnalyzeTextConfig,
	AzureContentSafety,
	BedrockGuardrails,
	DetectJailbreakConfig,
	GoogleModelArmor,
	Moderation,
	RegexRules,
	RequestRejection,
	RequestRejection1,
	Webhook
} from '@/gateway-config';
import {
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpsertPolicyResource
} from '@/hooks';
import { deepEqual, mergeEdits } from '@/mergeEdits';
import { TrafficPolicySection } from '@/pages/traffic/TrafficPolicySection';
import { cleanEmpty } from '@/policies/policyUtils';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import type { GatewayConfig, LlmGuardrail } from '@/types';

type BuiltinRule = 'ssn' | 'creditCard' | 'phoneNumber' | 'email' | 'caSin';
type GuardPhase = 'request' | 'response';
type GuardObject = NonNullable<LlmGuardrail['request']>[number];
type GuardKind =
	| 'builtin'
	| 'regex'
	| 'webhook'
	| 'openAIModeration'
	| 'bedrockGuardrails'
	| 'googleModelArmor'
	| 'azureContentSafety';
type GuardDraftBase = {
	kind: GuardKind;
	rejectionStatus: string;
	rejectionBody: string;
	policies?: unknown;
	// The saved guard this draft edits, so fields the form does not show are kept.
	source?: GuardObject;
};
type RemoteGuardDraftBase = GuardDraftBase & {
	failureMode: 'failClosed' | 'failOpen';
	action: 'reject' | 'audit';
};
type UnsupportedGuardDraft = {
	kind: 'unsupported';
	raw: GuardObject;
};
type BuiltinGuardDraft = GuardDraftBase & {
	kind: 'builtin';
	action: RegexAction;
	builtins: BuiltinRule[];
};
type RegexGuardDraft = GuardDraftBase & {
	kind: 'regex';
	action: RegexAction;
	patterns: string[];
};
type WebhookGuardDraft = RemoteGuardDraftBase & {
	kind: 'webhook';
	target: string;
};
type OpenAIModerationGuardDraft = RemoteGuardDraftBase & {
	kind: 'openAIModeration';
	model: string;
};
type BedrockGuardDraft = RemoteGuardDraftBase & {
	kind: 'bedrockGuardrails';
	guardrailIdentifier: string;
	guardrailVersion: string;
	region: string;
};
type GoogleModelArmorGuardDraft = RemoteGuardDraftBase & {
	kind: 'googleModelArmor';
	templateId: string;
	projectId: string;
	location: string;
};
type AzureContentSafetyGuardDraft = RemoteGuardDraftBase & {
	kind: 'azureContentSafety';
	endpoint: string;
	severityThreshold: string;
	analyzeApiVersion: string;
	blocklistNames: string;
	haltOnBlocklistHit: boolean;
	detectJailbreak: boolean;
	jailbreakApiVersion: string;
};
type GuardDraft =
	| UnsupportedGuardDraft
	| BuiltinGuardDraft
	| RegexGuardDraft
	| WebhookGuardDraft
	| OpenAIModerationGuardDraft
	| BedrockGuardDraft
	| GoogleModelArmorGuardDraft
	| AzureContentSafetyGuardDraft;
type SupportedGuardDraft = Exclude<GuardDraft, UnsupportedGuardDraft>;
type RemoteGuardDraft = Exclude<SupportedGuardDraft, BuiltinGuardDraft | RegexGuardDraft>;
type RegexAction = 'mask' | 'reject' | 'audit';
type RegexRulesShape = {
	action?: RegexAction;
	rules?: Array<{ builtin?: BuiltinRule; pattern?: string }>;
};
type GuardrailDraft = {
	email: boolean;
	request: GuardDraft[];
	response: GuardDraft[];
};

const builtinOptions: Array<{ value: BuiltinRule; label: string }> = [
	{ value: 'email', label: 'Email' },
	{ value: 'phoneNumber', label: 'Phone' },
	{ value: 'creditCard', label: 'Credit card' },
	{ value: 'ssn', label: 'SSN' },
	{ value: 'caSin', label: 'CA SIN' }
];

const requestGuardKinds: Array<EnumSelectorOption<GuardKind>> = [
	{
		value: 'builtin',
		label: 'Built-in detectors',
		description: 'Detect common sensitive data types with built-in regex rules.',
		icon: <ListChecks size={16} />
	},
	{
		value: 'regex',
		label: 'Custom regex',
		icon: <Braces size={16} />
	},
	{
		value: 'webhook',
		label: 'Webhook',
		icon: <ShieldCheck size={16} />
	},
	{
		value: 'openAIModeration',
		label: 'OpenAI Moderation',
		icon: <ProviderOptionIcon src={openAiIcon} />
	},
	{
		value: 'bedrockGuardrails',
		label: 'Bedrock Guardrails',
		icon: <ProviderOptionIcon src={bedrockIcon} />
	},
	{
		value: 'googleModelArmor',
		label: 'Google Model Armor',
		icon: <ProviderOptionIcon src={googleCloudIcon} />
	},
	{
		value: 'azureContentSafety',
		label: 'Azure Content Safety',
		icon: <ProviderOptionIcon src={azureIcon} />
	}
];

const responseGuardKinds: Array<EnumSelectorOption<GuardKind>> = requestGuardKinds.filter(
	kind => kind.value !== 'openAIModeration'
);

export function GuardrailsPage() {
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const policyQuery = useConfigResourcesByKind('llm.policy');
	const resource = policyQuery.data?.resources.find(resource => resource.id === 'guardrails');
	const guardrails = (resource?.value ?? null) as LlmGuardrail | null;
	const fileOwned = resource?.source === 'file';
	const isLoading = runtime.isLoading || policyQuery.isLoading;
	const error = runtime.error ?? policyQuery.error;
	const diffConfig = useRawGatewayConfig({ enabled: !isLoading && !(hybrid && !fileOwned) });
	const upsertPolicy = useUpsertPolicyResource();
	const deleteResource = useDeleteConfigResource();
	const help = useSchemaHelp();
	const saving = upsertPolicy.isPending || deleteResource.isPending;
	const saveError = upsertPolicy.error?.message ?? deleteResource.error?.message ?? null;
	const [removeAllOpen, setRemoveAllOpen] = useState(false);

	function save(nextGuardrails: LlmGuardrail) {
		upsertPolicy.mutate({
			kind: 'llm.policy',
			id: 'guardrails',
			value: nextGuardrails
		});
	}

	function remove() {
		deleteResource.mutate(
			{ kind: 'llm.policy', id: 'guardrails' },
			{
				onSuccess: () => setRemoveAllOpen(false)
			}
		);
	}

	return (
		<div className="page-stack">
			<PageHeader
				title="LLM Guardrails"
				description="Apply prompt and response guardrails to all LLM models."
				actions={
					guardrails ? (
						<Button
							danger
							icon={<Trash2 size={16} />}
							disabled={saving || (hybrid && fileOwned)}
							onClick={() => setRemoveAllOpen(true)}
						>
							Remove
						</Button>
					) : null
				}
			/>

			{saveError ? (
				<StatusBanner state="bad" title="Save failed">
					{saveError}
				</StatusBanner>
			) : null}

			<Panel>
				{isLoading ? (
					<StatusBanner state="loading" title="Loading guardrails" />
				) : error ? (
					<StatusBanner state="bad" title="Configuration API unavailable">
						{error.message}
					</StatusBanner>
				) : policyQuery.forbidden ? (
					<StatusBanner state="warn" title="Guardrails are hidden">
						Your access does not include viewing LLM policies.
					</StatusBanner>
				) : (
					<GuardrailsEditor
						key={JSON.stringify(guardrails ?? emptyGuardrails())}
						initial={guardrails ?? emptyGuardrails()}
						config={diffConfig.data}
						help={help}
						databaseBacked={hybrid && !fileOwned}
						saving={saving}
						saveError={saveError}
						onSave={save}
					/>
				)}
			</Panel>
			{removeAllOpen ? (
				<ConfirmDialog
					title="Remove all LLM guardrails?"
					destructive
					confirmLabel="Remove guardrails"
					confirmDisabled={saving}
					onCancel={() => setRemoveAllOpen(false)}
					onConfirm={remove}
				>
					<p>
						Remove all request and response guardrails and data tokenization? These protections will
						no longer apply to LLM traffic.
					</p>
				</ConfirmDialog>
			) : null}
		</div>
	);
}

function GuardrailsEditor(props: {
	initial: LlmGuardrail;
	config?: GatewayConfig | null;
	databaseBacked?: boolean;
	help: SchemaHelp;
	saving: boolean;
	saveError?: string | null;
	onSave: (guardrails: LlmGuardrail) => void;
}) {
	const initialDraft = useMemo(() => draftFromGuardrails(props.initial), [props.initial]);
	const [draft, setDraft] = useState<GuardrailDraft>(() => initialDraft);
	const [error, setError] = useState<string | null>(null);
	const value = buildGuardrails(draft, props.initial);
	const [initialValue] = useState(value);
	const dirty = !deepEqual(value, initialValue);
	const blocker = useBlocker({
		shouldBlockFn: ({ current, next }) => dirty && current.pathname !== next.pathname,
		enableBeforeUnload: dirty,
		withResolver: true
	});

	function validate() {
		const validationError = validateDraft(draft);
		setError(validationError);
		return !validationError;
	}

	function applyDraft(nextDraft: GuardrailDraft) {
		setDraft(nextDraft);
		const validationError = validateDraft(nextDraft);
		setError(validationError);
	}

	function save() {
		if (validate()) props.onSave(value);
	}

	return (
		<div className="guardrails-editor">
			{blocker.status === 'blocked' ? (
				<ConfirmDialog
					title="Discard unsaved changes?"
					destructive
					confirmLabel="Discard changes"
					onCancel={blocker.reset}
					onConfirm={blocker.proceed}
				>
					<p>Your guardrail changes have not been saved and will be lost.</p>
				</ConfirmDialog>
			) : null}
			{error ? (
				<StatusBanner state="bad" title="Invalid guardrails">
					{error}
				</StatusBanner>
			) : null}
			{props.saveError ? (
				<StatusBanner state="bad" title="Save failed">
					{props.saveError}
				</StatusBanner>
			) : null}
			<GuardrailSection
				phase="request"
				help={props.help}
				guards={draft.request}
				onChange={request => applyDraft({ ...draft, request })}
			/>
			<GuardrailSection
				phase="response"
				help={props.help}
				guards={draft.response}
				onChange={response => applyDraft({ ...draft, response })}
			/>
			<section className="policy-form-section guardrail-section">
				<div className="policy-form-section-header">
					<span className="policy-form-section-icon">
						<ShieldCheck size={17} />
					</span>
					<div>
						<h4>
							Data tokenization <Tag color="warning">(Beta)</Tag>
						</h4>
						<p>
							Replace sensitive data with temporary tokens before sending it to the model. Restore
							original values in replies, including streaming replies.
						</p>
					</div>
				</div>
				<div className="policy-form-section-body">
					<Checkbox
						checked={draft.email}
						onChange={event => applyDraft({ ...draft, email: event.target.checked })}
					>
						Email addresses
					</Checkbox>
					<p className="muted-copy">
						Detects standard ASCII email addresses in message text and tool arguments. Repeated
						addresses reuse the same token within a request. Tokens are private to each request.
					</p>
					<p className="muted-copy">
						This early feature applies only to Chat Completions, including streaming replies. Other
						APIs continue normally without email tokenization and can send email addresses to the
						provider unchanged. Images, attachments, metadata and tool definitions are not
						inspected. Request guards run before tokenization. Response guards run before
						restoration.
					</p>
				</div>
			</section>
			{dirty ? (
				<ConfigDiffSaveActions
					config={props.config}
					resourceDiff={
						props.databaseBacked
							? () => ({
									original: props.initial,
									modified: value
								})
							: undefined
					}
					diffTitle="Guardrails config diff"
					saveLabel="Save guardrails"
					saving={props.saving}
					onSave={save}
					beforeDiff={validate}
					applyDiff={next => setLlmGuardrails(next, value)}
				/>
			) : null}
		</div>
	);
}

function emptyGuardrails(): LlmGuardrail {
	return {
		request: [],
		response: []
	} as LlmGuardrail;
}

function GuardrailSection(props: {
	phase: GuardPhase;
	help: SchemaHelp;
	guards: GuardDraft[];
	onChange: (guards: GuardDraft[]) => void;
}) {
	const [guardDrawer, setGuardDrawer] = useStickyQueryParam('guard');
	const [deletingIndex, setDeletingIndex] = useState<number | null>(null);
	const title = props.phase === 'request' ? 'Request guards' : 'Response guards';
	const description =
		props.phase === 'request'
			? 'Inspect prompts before they reach the upstream model.'
			: 'Inspect model output before it is returned to the caller.';
	const addOpen = guardDrawer === `${props.phase}:new`;
	const rows = useRowKeys(props.guards.length);
	const editingIndex = guardDrawerIndex(guardDrawer, props.phase, props.guards.length);

	function closeGuardDrawer() {
		setGuardDrawer(null, 'replace');
	}

	function patch(index: number, next: GuardDraft) {
		props.onChange(props.guards.map((guard, guardIndex) => (guardIndex === index ? next : guard)));
	}

	return (
		<section className="policy-form-section guardrail-section">
			<div className="policy-form-section-header">
				<span className="policy-form-section-icon">
					<ShieldCheck size={17} />
				</span>
				<div>
					<h4>{title}</h4>
					<p>{description}</p>
				</div>
			</div>
			<div className="policy-form-section-body">
				{props.guards.length === 0 ? <p className="muted-copy">No guards configured.</p> : null}
				{props.guards.map((guard, index) => (
					<GuardCard
						key={rows.keys[index]}
						phase={props.phase}
						guard={guard}
						index={index}
						onEdit={() => setGuardDrawer(`${props.phase}:${index}`)}
						onRemove={() => setDeletingIndex(index)}
					/>
				))}
				<AddGuardButton onOpen={() => setGuardDrawer(`${props.phase}:new`)} />
				{addOpen ? (
					<AddGuardModal
						phase={props.phase}
						help={props.help}
						onClose={closeGuardDrawer}
						onAdd={guard => {
							props.onChange([...props.guards, guard]);
							closeGuardDrawer();
						}}
					/>
				) : null}
				{editingIndex != null && props.guards[editingIndex] ? (
					<EditGuardDrawer
						phase={props.phase}
						help={props.help}
						guard={props.guards[editingIndex]}
						onClose={closeGuardDrawer}
						onApply={guard => {
							patch(editingIndex, guard);
							closeGuardDrawer();
						}}
					/>
				) : null}
				{deletingIndex != null && props.guards[deletingIndex] ? (
					<ConfirmDialog
						title="Remove guardrail?"
						destructive
						confirmLabel="Remove guardrail"
						onCancel={() => setDeletingIndex(null)}
						onConfirm={() => {
							rows.remove(deletingIndex);
							props.onChange(props.guards.filter((_, guardIndex) => guardIndex !== deletingIndex));
							setDeletingIndex(null);
						}}
					>
						<p>
							Remove the <strong>{guardKindLabel(props.guards[deletingIndex].kind)}</strong> guard?
							This takes effect immediately.
						</p>
					</ConfirmDialog>
				) : null}
			</div>
		</section>
	);
}

function AddGuardButton(props: { onOpen: () => void }) {
	return (
		<Button icon={<Plus size={16} />} onClick={props.onOpen}>
			Add guard
		</Button>
	);
}

function AddGuardModal(props: {
	phase: GuardPhase;
	help: SchemaHelp;
	onClose: () => void;
	onAdd: (guard: GuardDraft) => void;
}) {
	const options = props.phase === 'request' ? requestGuardKinds : responseGuardKinds;
	const schemaPath = ['$defs', props.phase === 'request' ? 'RequestGuard' : 'ResponseGuard'];
	const [kind, setKind] = useState<GuardKind | ''>('');
	const [guard, setGuard] = useState<GuardDraft | null>(null);
	const merged = useMergedEdits(undefined, guard ? buildGuard(guard) : undefined, schemaPath);

	function selectKind(value: string) {
		const nextKind = value as GuardKind;
		setKind(nextKind);
		setGuard(emptyGuardDraft(nextKind));
		merged.reset(undefined);
	}

	return (
		<Drawer
			title={`Add ${props.phase} guard`}
			onClose={props.onClose}
			dirty={guard != null}
			raw={{
				schemaPath,
				// Before a type is chosen, raw mode starts from nothing.
				value: () => merged.value ?? null,
				onChange: value => {
					const next = draftFromGuard(value as GuardObject);
					setGuard(next);
					merged.reset(value);
					if (next.kind !== 'unsupported') setKind(next.kind);
				},
				empty: buildGuard(emptyGuardDraft())
			}}
			footer={requestClose => (
				<div className="button-row">
					<Button onClick={requestClose}>Cancel</Button>
					<DrawerSaveButton
						disabled={!merged.value}
						reason="Choose a guard type first."
						onClick={() => guard && merged.value && props.onAdd(withValue(guard, merged.value))}
					>
						<Plus size={16} />
						Add guard
					</DrawerSaveButton>
				</div>
			)}
		>
			<FieldGroup label="Guard type" tooltip={guardTypeHelp(props.phase, props.help)}>
				<EnumSelector
					ariaLabel="Guard type"
					value={kind}
					options={options}
					schema={props.help.node(schemaPath)}
					placeholder="Select guard type"
					allowEmpty
					onChange={selectKind}
				/>
			</FieldGroup>
			{guard?.kind === 'unsupported' ? (
				<UnsupportedInForm supports="the guard types and options it lists" />
			) : guard ? (
				<section className="guardrail-rule-card compact">
					<GuardFields phase={props.phase} help={props.help} guard={guard} onChange={setGuard} />
				</section>
			) : null}
		</Drawer>
	);
}

function GuardCard(props: {
	phase: GuardPhase;
	guard: GuardDraft;
	index: number;
	onEdit: () => void;
	onRemove: () => void;
}) {
	return (
		<section className="guardrail-summary-card">
			<div className="guardrail-rule-header">
				<span className="guardrail-rule-title">
					{guardKindIcon(props.guard.kind)}
					<strong>{guardKindLabel(props.guard.kind)}</strong>
				</span>
				<div className="button-row compact">
					<Button
						className="table-action"
						size="small"
						icon={<Pencil size={14} />}
						onClick={props.onEdit}
					>
						Edit
					</Button>
					<Button
						className="table-action danger"
						size="small"
						icon={<Trash2 size={14} />}
						onClick={props.onRemove}
					>
						Remove
					</Button>
				</div>
			</div>
			<p className="muted-copy">{guardSummary(props.guard)}</p>
			{props.guard.kind === 'unsupported' ? (
				<Collapse
					size="small"
					items={[
						{
							key: 'raw',
							label: 'Raw guard YAML',
							children: <YamlBlock value={props.guard.raw} />
						}
					]}
				/>
			) : null}
			{props.guard.kind !== 'unsupported' && props.guard.policies ? (
				<Collapse
					size="small"
					items={[
						{
							key: 'policies',
							label: 'Backend policies',
							children: <YamlBlock value={props.guard.policies} />
						}
					]}
				/>
			) : null}
		</section>
	);
}

function EditGuardDrawer(props: {
	phase: GuardPhase;
	help: SchemaHelp;
	guard: GuardDraft;
	onClose: () => void;
	onApply: (guard: GuardDraft) => void;
}) {
	const schemaPath = ['$defs', props.phase === 'request' ? 'RequestGuard' : 'ResponseGuard'];
	const [draft, setDraft] = useState<GuardDraft>(props.guard);
	const merged = useMergedEdits(buildGuard(props.guard), buildGuard(draft), schemaPath);

	return (
		<Drawer
			title={`Edit ${props.phase} guard`}
			onClose={props.onClose}
			dirty={JSON.stringify(draft) !== JSON.stringify(props.guard)}
			raw={{
				schemaPath,
				value: () => merged.value,
				onChange: value => {
					setDraft(draftFromGuard(value as GuardObject));
					merged.reset(value);
				},
				empty: buildGuard(emptyGuardDraft())
			}}
			footer={requestClose => (
				<div className="button-row">
					<Button onClick={requestClose}>Cancel</Button>
					<DrawerSaveButton onClick={() => props.onApply(withValue(draft, merged.value))}>
						<Save size={16} />
						Apply changes
					</DrawerSaveButton>
				</div>
			)}
		>
			{draft.kind === 'unsupported' ? (
				<UnsupportedInForm supports="the guard types and options it lists" />
			) : (
				<>
					<FieldGroup label="Guard type" tooltip={guardTypeHelp(props.phase, props.help)}>
						<EnumSelector
							ariaLabel="Guard type"
							value={draft.kind}
							options={props.phase === 'request' ? requestGuardKinds : responseGuardKinds}
							schema={props.help.node(schemaPath)}
							onChange={value => {
								setDraft(emptyGuardDraft(value));
								merged.reset(undefined);
							}}
						/>
					</FieldGroup>
					<section className="guardrail-rule-card compact">
						<GuardFields phase={props.phase} help={props.help} guard={draft} onChange={setDraft} />
					</section>
				</>
			)}
		</Drawer>
	);
}

function GuardFields(props: {
	phase: GuardPhase;
	help: SchemaHelp;
	guard: SupportedGuardDraft;
	onChange: (guard: SupportedGuardDraft) => void;
	patch?: (next: Partial<SupportedGuardDraft>) => void;
}) {
	const patch =
		props.patch ??
		((next: Partial<SupportedGuardDraft>) =>
			props.onChange({ ...props.guard, ...next } as SupportedGuardDraft));
	return (
		<>
			{props.guard.kind === 'builtin' ? (
				<BuiltinGuardFields
					phase={props.phase}
					help={props.help}
					guard={props.guard}
					onChange={props.onChange}
				/>
			) : null}
			{props.guard.kind === 'regex' ? (
				<RegexGuardFields
					phase={props.phase}
					help={props.help}
					guard={props.guard}
					onChange={props.onChange}
				/>
			) : null}
			{props.guard.kind === 'webhook' ? (
				<WebhookGuardFields help={props.help} guard={props.guard} onChange={patch} />
			) : null}
			{props.guard.kind === 'openAIModeration' ? (
				<OpenAIModerationFields help={props.help} guard={props.guard} onChange={patch} />
			) : null}
			{props.guard.kind === 'bedrockGuardrails' ? (
				<BedrockGuardFields help={props.help} guard={props.guard} onChange={patch} />
			) : null}
			{props.guard.kind === 'googleModelArmor' ? (
				<GoogleModelArmorFields help={props.help} guard={props.guard} onChange={patch} />
			) : null}
			{props.guard.kind === 'azureContentSafety' ? (
				<AzureContentSafetyFields
					phase={props.phase}
					help={props.help}
					guard={props.guard}
					onChange={patch}
				/>
			) : null}
			{props.guard.kind !== 'builtin' && props.guard.kind !== 'regex' ? (
				<>
					<RemoteGuardFields help={props.help} guard={props.guard} onChange={patch} />
					<TrafficPolicySection
						title="Backend policies"
						schemaRoot="SimpleLocalBackendPolicies"
						policies={props.guard.policies as Record<string, unknown> | null | undefined}
						onChange={policies => patch({ policies: policies ?? undefined })}
					/>
					{props.guard.action === 'reject' ? (
						<RejectionFields
							phase={props.phase}
							help={props.help}
							guard={props.guard}
							onChange={patch}
						/>
					) : null}
				</>
			) : null}
		</>
	);
}

function BuiltinGuardFields(props: {
	phase: GuardPhase;
	help: SchemaHelp;
	guard: BuiltinGuardDraft;
	onChange: (guard: SupportedGuardDraft) => void;
}) {
	function patch(next: Partial<BuiltinGuardDraft>) {
		props.onChange({ ...props.guard, ...next });
	}
	return (
		<>
			<FieldGroup
				label="Action"
				path="regex.action"
				tooltip={props.help.field<RegexRules>('RegexRules', 'action')}
			>
				<EnumSelector
					ariaLabel="Action"
					value={props.guard.action}
					options={[
						{
							value: 'reject',
							label: 'Reject request',
							description: 'Reject the request when a detector matches.'
						},
						{
							value: 'mask',
							label: 'Mask matched text',
							description: 'Replace matched content and continue.'
						},
						{
							value: 'audit',
							label: 'Audit',
							description: 'Record matches without rejecting or masking.'
						}
					]}
					schema={props.help.node(['$defs', 'RegexRules', 'properties', 'action'])}
					onChange={value => patch({ action: value })}
				/>
			</FieldGroup>
			<FieldGroup
				className="guardrail-builtins"
				label="Built-in detectors"
				path="regex.rules"
				tooltip={props.help.field<RegexRules>('RegexRules', 'rules')}
			>
				<div className="method-grid">
					{builtinOptions.map(option => {
						const selected = props.guard.builtins.includes(option.value);
						return (
							<Button
								shape="round"
								type={selected ? 'primary' : 'default'}
								aria-pressed={selected}
								key={option.value}
								onClick={() =>
									patch({
										builtins: selected
											? props.guard.builtins.filter(item => item !== option.value)
											: [...props.guard.builtins, option.value]
									})
								}
							>
								{option.label}
							</Button>
						);
					})}
				</div>
			</FieldGroup>
			{props.guard.action === 'reject' ? (
				<RejectionFields
					phase={props.phase}
					help={props.help}
					guard={props.guard}
					onChange={next => patch(next as Partial<BuiltinGuardDraft>)}
				/>
			) : null}
		</>
	);
}

function RegexGuardFields(props: {
	phase: GuardPhase;
	help: SchemaHelp;
	guard: RegexGuardDraft;
	onChange: (guard: SupportedGuardDraft) => void;
}) {
	function patch(next: Partial<RegexGuardDraft>) {
		props.onChange({ ...props.guard, ...next });
	}
	return (
		<>
			<FieldGroup
				label="Action"
				path="regex.action"
				tooltip={props.help.field<RegexRules>('RegexRules', 'action')}
			>
				<EnumSelector
					ariaLabel="Action"
					value={props.guard.action}
					options={[
						{
							value: 'reject',
							label: 'Reject request',
							description: 'Reject the request when a regex matches.'
						},
						{
							value: 'mask',
							label: 'Mask matched text',
							description: 'Replace matched content and continue.'
						},
						{
							value: 'audit',
							label: 'Audit',
							description: 'Record matches without rejecting or masking.'
						}
					]}
					schema={props.help.node(['$defs', 'RegexRules', 'properties', 'action'])}
					onChange={value => patch({ action: value })}
				/>
			</FieldGroup>
			<PatternList
				help={props.help}
				patterns={props.guard.patterns}
				onChange={patterns => patch({ patterns })}
			/>
			{props.guard.action === 'reject' ? (
				<RejectionFields
					phase={props.phase}
					help={props.help}
					guard={props.guard}
					onChange={next => patch(next as Partial<RegexGuardDraft>)}
				/>
			) : null}
		</>
	);
}

function WebhookGuardFields(props: {
	help: SchemaHelp;
	guard: WebhookGuardDraft;
	onChange: (next: Partial<SupportedGuardDraft>) => void;
}) {
	return (
		<Field
			label="Webhook target"
			path="webhook.target.host"
			tooltip={props.help.field<Webhook>('Webhook', 'target')}
			hint="Backend host URL for guardrail checks."
		>
			<Input
				value={props.guard.target}
				onChange={event =>
					props.onChange({
						target: event.target.value
					} as Partial<SupportedGuardDraft>)
				}
				placeholder="http://guardrail.internal:8080"
			/>
		</Field>
	);
}

function RemoteGuardFields(props: {
	help: SchemaHelp;
	guard: RemoteGuardDraft;
	onChange: (next: Partial<SupportedGuardDraft>) => void;
}) {
	return (
		<div className="form-grid">
			<FieldGroup
				label="Failure mode"
				path={`${props.guard.kind}.failureMode`}
				tooltip={props.help.field<Moderation>('Moderation', 'failureMode')}
			>
				<EnumSelector
					ariaLabel="Failure mode"
					value={props.guard.failureMode}
					options={[
						{
							value: 'failClosed',
							label: 'Fail closed',
							description: 'Reject when the provider is unavailable or errors.'
						},
						{
							value: 'failOpen',
							label: 'Fail open',
							description: 'Continue when the provider is unavailable or errors.'
						}
					]}
					schema={props.help.node(['$defs', 'Moderation', 'properties', 'failureMode'])}
					onChange={value =>
						props.onChange({
							failureMode: value
						} as Partial<SupportedGuardDraft>)
					}
				/>
			</FieldGroup>
			<FieldGroup
				label="Action"
				path={`${props.guard.kind}.action`}
				tooltip={props.help.field<Moderation>('Moderation', 'action')}
			>
				<EnumSelector
					ariaLabel="Action"
					value={props.guard.action}
					options={[
						{
							value: 'reject',
							label: 'Reject',
							description: 'Enforce the provider verdict.'
						},
						{
							value: 'audit',
							label: 'Audit',
							description: 'Record the verdict without blocking.'
						}
					]}
					schema={props.help.node(['$defs', 'Moderation', 'properties', 'action'])}
					onChange={value =>
						props.onChange({
							action: value
						} as Partial<SupportedGuardDraft>)
					}
				/>
			</FieldGroup>
		</div>
	);
}

function OpenAIModerationFields(props: {
	help: SchemaHelp;
	guard: OpenAIModerationGuardDraft;
	onChange: (next: Partial<SupportedGuardDraft>) => void;
}) {
	return (
		<Field
			label="Moderation model"
			path="openAIModeration.model"
			tooltip={props.help.field<Moderation>('Moderation', 'model')}
			hint="Optional. Defaults to omni-moderation-latest."
		>
			<Input
				value={props.guard.model}
				onChange={event =>
					props.onChange({
						model: event.target.value
					} as Partial<SupportedGuardDraft>)
				}
				placeholder="omni-moderation-latest"
			/>
		</Field>
	);
}

function BedrockGuardFields(props: {
	help: SchemaHelp;
	guard: BedrockGuardDraft;
	onChange: (next: Partial<SupportedGuardDraft>) => void;
}) {
	return (
		<div className="form-grid">
			<Field
				label="Guardrail identifier"
				path="bedrockGuardrails.guardrailIdentifier"
				tooltip={props.help.field<BedrockGuardrails>('BedrockGuardrails', 'guardrailIdentifier')}
			>
				<Input
					value={props.guard.guardrailIdentifier}
					onChange={event =>
						props.onChange({
							guardrailIdentifier: event.target.value
						} as Partial<SupportedGuardDraft>)
					}
				/>
			</Field>
			<Field
				label="Guardrail version"
				path="bedrockGuardrails.guardrailVersion"
				tooltip={props.help.field<BedrockGuardrails>('BedrockGuardrails', 'guardrailVersion')}
			>
				<Input
					value={props.guard.guardrailVersion}
					onChange={event =>
						props.onChange({
							guardrailVersion: event.target.value
						} as Partial<SupportedGuardDraft>)
					}
				/>
			</Field>
			<Field
				label="AWS region"
				path="bedrockGuardrails.region"
				tooltip={props.help.field<BedrockGuardrails>('BedrockGuardrails', 'region')}
			>
				<CloudRegionCombobox
					cloud="aws"
					ariaLabel="AWS region"
					value={props.guard.region}
					onChange={value =>
						props.onChange({
							region: value
						} as Partial<SupportedGuardDraft>)
					}
					placeholder="us-west-2"
				/>
			</Field>
		</div>
	);
}

function GoogleModelArmorFields(props: {
	help: SchemaHelp;
	guard: GoogleModelArmorGuardDraft;
	onChange: (next: Partial<SupportedGuardDraft>) => void;
}) {
	return (
		<div className="form-grid">
			<Field
				label="Template ID"
				path="googleModelArmor.templateId"
				tooltip={props.help.field<GoogleModelArmor>('GoogleModelArmor', 'templateId')}
			>
				<Input
					value={props.guard.templateId}
					onChange={event =>
						props.onChange({
							templateId: event.target.value
						} as Partial<SupportedGuardDraft>)
					}
				/>
			</Field>
			<Field
				label="Project ID"
				path="googleModelArmor.projectId"
				tooltip={props.help.field<GoogleModelArmor>('GoogleModelArmor', 'projectId')}
			>
				<Input
					value={props.guard.projectId}
					onChange={event =>
						props.onChange({
							projectId: event.target.value
						} as Partial<SupportedGuardDraft>)
					}
				/>
			</Field>
			<Field
				label="Location"
				path="googleModelArmor.location"
				tooltip={props.help.field<GoogleModelArmor>('GoogleModelArmor', 'location')}
				hint="Optional. Defaults to us-central1."
			>
				<CloudRegionCombobox
					cloud="google"
					ariaLabel="Location"
					value={props.guard.location}
					onChange={value =>
						props.onChange({
							location: value
						} as Partial<SupportedGuardDraft>)
					}
					placeholder="us-central1"
				/>
			</Field>
		</div>
	);
}

function AzureContentSafetyFields(props: {
	phase: GuardPhase;
	help: SchemaHelp;
	guard: AzureContentSafetyGuardDraft;
	onChange: (next: Partial<SupportedGuardDraft>) => void;
}) {
	return (
		<>
			<Field
				label="Endpoint"
				path="azureContentSafety.endpoint"
				tooltip={props.help.field<AzureContentSafety>('AzureContentSafety', 'endpoint')}
			>
				<Input
					value={props.guard.endpoint}
					onChange={event =>
						props.onChange({
							endpoint: event.target.value
						} as Partial<SupportedGuardDraft>)
					}
					placeholder="resource.cognitiveservices.azure.com"
				/>
			</Field>
			<div className="form-grid">
				<Field
					label="Severity threshold"
					path="azureContentSafety.analyzeText.severityThreshold"
					tooltip={props.help.field<AnalyzeTextConfig>('AnalyzeTextConfig', 'severityThreshold')}
					hint="Optional. 0-6; default is 2."
				>
					<Input
						value={props.guard.severityThreshold}
						onChange={event =>
							props.onChange({
								severityThreshold: event.target.value
							} as Partial<SupportedGuardDraft>)
						}
						placeholder="2"
					/>
				</Field>
				<Field
					label="Analyze API version"
					path="azureContentSafety.analyzeText.apiVersion"
					tooltip={props.help.field<AnalyzeTextConfig>('AnalyzeTextConfig', 'apiVersion')}
				>
					<Input
						value={props.guard.analyzeApiVersion}
						onChange={event =>
							props.onChange({
								analyzeApiVersion: event.target.value
							} as Partial<SupportedGuardDraft>)
						}
						placeholder="2024-09-01"
					/>
				</Field>
				<Field
					label="Blocklists"
					path="azureContentSafety.analyzeText.blocklistNames"
					tooltip={props.help.field<AnalyzeTextConfig>('AnalyzeTextConfig', 'blocklistNames')}
					hint="Comma-separated names."
				>
					<Input
						value={props.guard.blocklistNames}
						onChange={event =>
							props.onChange({
								blocklistNames: event.target.value
							} as Partial<SupportedGuardDraft>)
						}
					/>
				</Field>
			</div>
			<Checkbox
				checked={props.guard.haltOnBlocklistHit}
				onChange={event =>
					props.onChange({
						haltOnBlocklistHit: event.target.checked
					} as Partial<SupportedGuardDraft>)
				}
			>
				Halt on blocklist hit
			</Checkbox>
			{props.phase === 'request' ? (
				<>
					<Checkbox
						checked={props.guard.detectJailbreak}
						onChange={event =>
							props.onChange({
								detectJailbreak: event.target.checked
							} as Partial<SupportedGuardDraft>)
						}
					>
						Detect jailbreak attempts
					</Checkbox>
					{props.guard.detectJailbreak ? (
						<Field
							label="Jailbreak API version"
							path="azureContentSafety.detectJailbreak.apiVersion"
							tooltip={props.help.field<DetectJailbreakConfig>(
								'DetectJailbreakConfig',
								'apiVersion'
							)}
						>
							<Input
								value={props.guard.jailbreakApiVersion}
								onChange={event =>
									props.onChange({
										jailbreakApiVersion: event.target.value
									} as Partial<SupportedGuardDraft>)
								}
								placeholder="2024-02-15-preview"
							/>
						</Field>
					) : null}
				</>
			) : null}
		</>
	);
}

function RejectionFields(props: {
	phase: GuardPhase;
	help: SchemaHelp;
	guard: GuardDraftBase;
	onChange: (next: Partial<SupportedGuardDraft>) => void;
}) {
	return (
		<div className="form-grid">
			<Field
				label="Rejection status"
				path="rejection.status"
				tooltip={
					props.phase === 'request'
						? props.help.field<RequestRejection>('RequestRejection', 'status')
						: props.help.field<RequestRejection1>('RequestRejection1', 'status')
				}
			>
				<Input
					value={props.guard.rejectionStatus}
					onChange={event =>
						props.onChange({
							rejectionStatus: event.target.value
						} as Partial<SupportedGuardDraft>)
					}
					placeholder="403"
				/>
			</Field>
			<Field
				label="Rejection body"
				path="rejection.body"
				tooltip={
					props.phase === 'request'
						? props.help.field<RequestRejection>(
								'RequestRejection',
								'body',
								'Response body returned when content is rejected.'
							)
						: props.help.field<RequestRejection1>(
								'RequestRejection1',
								'body',
								'Response body returned when content is rejected.'
							)
				}
			>
				<Input.TextArea
					rows={4}
					value={props.guard.rejectionBody}
					onChange={event =>
						props.onChange({
							rejectionBody: event.target.value
						} as Partial<SupportedGuardDraft>)
					}
					placeholder="The request was rejected due to inappropriate content"
				/>
			</Field>
		</div>
	);
}

function PatternList(props: {
	help: SchemaHelp;
	patterns: string[];
	onChange: (patterns: string[]) => void;
}) {
	const rows = useRowKeys(props.patterns.length);
	return (
		<FieldGroup
			className="guardrail-pattern-list"
			label="Custom regex patterns"
			path="regex.rules"
			tooltip={props.help.field<RegexRules>('RegexRules', 'rules')}
		>
			{props.patterns.map((pattern, index) => (
				<div className="guardrail-pattern-row" key={rows.keys[index]}>
					<Input
						className="mono-input"
						value={pattern}
						onChange={event =>
							props.onChange(
								props.patterns.map((item, itemIndex) =>
									itemIndex === index ? event.target.value : item
								)
							)
						}
						placeholder="(?i)secret-[a-z0-9]+"
					/>
					<Button
						className="guardrail-pattern-remove"
						danger
						aria-label="Remove pattern"
						icon={<Trash2 size={16} />}
						onClick={() => {
							rows.remove(index);
							props.onChange(props.patterns.filter((_, itemIndex) => itemIndex !== index));
						}}
					/>
				</div>
			))}
			<Button icon={<Plus size={16} />} onClick={() => props.onChange([...props.patterns, ''])}>
				Add pattern
			</Button>
		</FieldGroup>
	);
}

function draftFromGuardrails(guardrails: LlmGuardrail): GuardrailDraft {
	return {
		request: (guardrails.request ?? []).map(draftFromGuard),
		response: ((guardrails.response ?? []) as GuardObject[]).map(draftFromGuard),
		email: guardrails.tokenization?.email ?? false
	};
}

function draftFromGuard(guard: GuardObject): GuardDraft {
	const draft = parseGuard(guard);
	return draft.kind === 'unsupported' ? draft : { ...draft, source: guard };
}

function parseGuard(guard: GuardObject): GuardDraft {
	const base = rejectionDraft(guard);
	if ('regex' in guard && guard.regex && typeof guard.regex === 'object') {
		const regex = guard.regex as RegexRulesShape;
		const rules = Array.isArray(regex.rules) ? regex.rules : [];
		const action = regex.action ?? 'mask';
		const builtins = rules.flatMap(rule =>
			'builtin' in rule ? [rule.builtin as BuiltinRule] : []
		);
		const patterns = rules.flatMap(rule => ('pattern' in rule ? [String(rule.pattern)] : []));
		// The form edits either built-in detectors or patterns; a guard with both
		// (or neither) is edited as raw YAML.
		if (Boolean(builtins.length) === Boolean(patterns.length))
			return { kind: 'unsupported', raw: guard };
		return builtins.length
			? ({ ...base, kind: 'builtin', action, builtins } satisfies BuiltinGuardDraft)
			: ({ ...base, kind: 'regex', action, patterns } satisfies RegexGuardDraft);
	}
	if ('webhook' in guard && guard.webhook && typeof guard.webhook === 'object') {
		const webhook = guard.webhook as Record<string, unknown>;
		if ('service' in valueRecord(webhook.target)) return { kind: 'unsupported', raw: guard };
		return {
			...base,
			kind: 'webhook',
			target: targetToHost(webhook.target),
			...remoteDraft(webhook),
			policies: valueRecord(webhook.target).policies
		};
	}
	if (
		'openAIModeration' in guard &&
		guard.openAIModeration &&
		typeof guard.openAIModeration === 'object'
	) {
		const moderation = guard.openAIModeration as Record<string, unknown>;
		return {
			...base,
			...remoteDraft(moderation),
			kind: 'openAIModeration',
			model: String(moderation.model ?? ''),
			policies: moderation.policies
		};
	}
	if (
		'bedrockGuardrails' in guard &&
		guard.bedrockGuardrails &&
		typeof guard.bedrockGuardrails === 'object'
	) {
		const bedrock = guard.bedrockGuardrails as Record<string, unknown>;
		return {
			...base,
			...remoteDraft(bedrock),
			kind: 'bedrockGuardrails',
			guardrailIdentifier: String(bedrock.guardrailIdentifier ?? ''),
			guardrailVersion: String(bedrock.guardrailVersion ?? ''),
			region: String(bedrock.region ?? ''),
			policies: bedrock.policies
		};
	}
	if (
		'googleModelArmor' in guard &&
		guard.googleModelArmor &&
		typeof guard.googleModelArmor === 'object'
	) {
		const google = guard.googleModelArmor as Record<string, unknown>;
		return {
			...base,
			...remoteDraft(google),
			kind: 'googleModelArmor',
			templateId: String(google.templateId ?? ''),
			projectId: String(google.projectId ?? ''),
			location: String(google.location ?? ''),
			policies: google.policies
		};
	}
	if (
		'azureContentSafety' in guard &&
		guard.azureContentSafety &&
		typeof guard.azureContentSafety === 'object'
	) {
		const azure = guard.azureContentSafety as Record<string, unknown>;
		const analyze = valueRecord(azure.analyzeText);
		const jailbreak = valueRecord(azure.detectJailbreak);
		return {
			...base,
			...remoteDraft(azure),
			kind: 'azureContentSafety',
			endpoint: String(azure.endpoint ?? ''),
			severityThreshold: analyze.severityThreshold == null ? '' : String(analyze.severityThreshold),
			analyzeApiVersion: String(analyze.apiVersion ?? ''),
			blocklistNames: Array.isArray(analyze.blocklistNames)
				? analyze.blocklistNames.join(', ')
				: '',
			haltOnBlocklistHit: Boolean(analyze.haltOnBlocklistHit),
			detectJailbreak: Boolean(azure.detectJailbreak),
			jailbreakApiVersion: String(jailbreak.apiVersion ?? ''),
			policies: azure.policies
		};
	}
	return { kind: 'unsupported', raw: guard };
}

function remoteDraft(
	value: Record<string, unknown>
): Pick<RemoteGuardDraftBase, 'failureMode' | 'action'> {
	return {
		failureMode: value.failureMode === 'failOpen' ? 'failOpen' : 'failClosed',
		action: value.action === 'audit' ? 'audit' : 'reject'
	};
}

function rejectionDraft(
	guard: GuardObject
): Pick<GuardDraftBase, 'rejectionStatus' | 'rejectionBody'> {
	return {
		rejectionStatus: guard.rejection?.status ? String(guard.rejection.status) : '',
		rejectionBody: typeof guard.rejection?.body === 'string' ? guard.rejection.body : ''
	};
}

// Each guard keeps the fields the form hides through its `source`; other
// guardrail settings (e.g. `streaming`) come from the original.
function buildGuardrails(draft: GuardrailDraft, original: LlmGuardrail): LlmGuardrail {
	const request = draft.request.map(buildGuard);
	const response = draft.response.map(buildGuard);
	return cleanEmpty({
		...original,
		request: request.length ? request : undefined,
		response: response.length ? response : undefined,
		tokenization: draft.email ? { email: true } : undefined
	}) as LlmGuardrail;
}

// Applies the form's fields onto the guard's source, keeping fields the form
// does not show (see mergeEdits).
function buildGuard(guard: GuardDraft): GuardObject {
	const built = buildGuardFields(guard);
	if (guard.kind === 'unsupported' || !guard.source) return built;
	const baseline = buildGuardFields(parseGuard(guard.source));
	return mergeEdits(guard.source, baseline, built).value as GuardObject;
}

// A drawer's draft with the guard it saves. The draft keeps the form's fields
// (which the guardrails page validates) even where the guard would not parse
// back into them, e.g. a regex guard with no patterns yet.
function withValue(guard: GuardDraft, value: GuardObject): GuardDraft {
	return guard.kind === 'unsupported' ? { ...guard, raw: value } : { ...guard, source: value };
}

function buildGuardFields(guard: GuardDraft): GuardObject {
	switch (guard.kind) {
		case 'unsupported':
			return guard.raw;
		case 'builtin':
			return buildBuiltinGuard(guard);
		case 'regex':
			return buildRegexGuard(guard);
		case 'webhook':
			return withRejection(guard, {
				webhook: cleanEmpty({
					target: cleanEmpty({ host: guard.target.trim(), policies: guard.policies }),
					...remoteValue(guard)
				})
			});
		case 'openAIModeration':
			return withRejection(guard, {
				openAIModeration: cleanEmpty({
					...remoteValue(guard),
					model: guard.model.trim() || undefined,
					policies: guard.policies
				})
			});
		case 'bedrockGuardrails':
			return withRejection(guard, {
				bedrockGuardrails: cleanEmpty({
					...remoteValue(guard),
					guardrailIdentifier: guard.guardrailIdentifier.trim(),
					guardrailVersion: guard.guardrailVersion.trim(),
					region: guard.region.trim(),
					policies: guard.policies
				})
			});
		case 'googleModelArmor':
			return withRejection(guard, {
				googleModelArmor: cleanEmpty({
					...remoteValue(guard),
					templateId: guard.templateId.trim(),
					projectId: guard.projectId.trim(),
					location: guard.location.trim() || undefined,
					policies: guard.policies
				})
			});
		case 'azureContentSafety':
			return withRejection(guard, {
				azureContentSafety: cleanEmpty({
					...remoteValue(guard),
					endpoint: guard.endpoint.trim(),
					policies: guard.policies,
					analyzeText: cleanEmpty({
						severityThreshold: guard.severityThreshold.trim()
							? Number(guard.severityThreshold)
							: undefined,
						apiVersion: guard.analyzeApiVersion.trim() || undefined,
						blocklistNames: commaList(guard.blocklistNames),
						haltOnBlocklistHit: guard.haltOnBlocklistHit || undefined
					}),
					detectJailbreak: guard.detectJailbreak
						? cleanEmpty({
								apiVersion: guard.jailbreakApiVersion.trim() || undefined
							})
						: undefined
				})
			});
	}
}

function remoteValue(guard: RemoteGuardDraftBase) {
	return {
		failureMode: guard.failureMode === 'failClosed' ? undefined : guard.failureMode,
		action: guard.action === 'reject' ? undefined : guard.action
	};
}

function buildBuiltinGuard(guard: BuiltinGuardDraft): GuardObject {
	const rules = [...guard.builtins.map(builtin => ({ builtin }))];
	return withRejection(guard, {
		regex: {
			action: guard.action,
			rules
		}
	});
}

function buildRegexGuard(guard: RegexGuardDraft): GuardObject {
	return withRejection(guard, {
		regex: {
			action: guard.action,
			rules: guard.patterns
				.filter(pattern => pattern.trim())
				.map(pattern => ({ pattern: pattern.trim() }))
		}
	});
}

function withRejection(guard: GuardDraftBase, value: Record<string, unknown>): GuardObject {
	return cleanEmpty({
		...value,
		rejection:
			guard.rejectionStatus.trim() || guard.rejectionBody.trim()
				? {
						status: guard.rejectionStatus.trim() ? Number(guard.rejectionStatus) : undefined,
						body: guard.rejectionBody.trim() || undefined
					}
				: undefined
	}) as GuardObject;
}

function emptyGuardDraft(kind: GuardKind = 'builtin'): SupportedGuardDraft {
	const base = { kind, rejectionStatus: '', rejectionBody: '' };
	const remote = { ...base, failureMode: 'failClosed', action: 'reject' } as const;
	switch (kind) {
		case 'builtin':
			return { ...base, kind, action: 'reject', builtins: ['email'] };
		case 'regex':
			return { ...base, kind, action: 'reject', patterns: [''] };
		case 'webhook':
			return { ...remote, kind, target: '' };
		case 'openAIModeration':
			return { ...remote, kind, model: '' };
		case 'bedrockGuardrails':
			return {
				...remote,
				kind,
				guardrailIdentifier: '',
				guardrailVersion: '',
				region: ''
			};
		case 'googleModelArmor':
			return { ...remote, kind, templateId: '', projectId: '', location: '' };
		case 'azureContentSafety':
			return {
				...remote,
				kind,
				endpoint: '',
				severityThreshold: '',
				analyzeApiVersion: '',
				blocklistNames: '',
				haltOnBlocklistHit: false,
				detectJailbreak: false,
				jailbreakApiVersion: ''
			};
	}
}

function validateDraft(draft: GuardrailDraft) {
	const guards = [...draft.request, ...draft.response];
	for (const guard of guards) {
		if (guard.kind === 'unsupported') continue;
		if (guard.kind === 'builtin' && guard.builtins.length === 0) {
			return 'Each built-in detector guard needs at least one detector.';
		}
		if (guard.kind === 'regex' && guard.patterns.every(pattern => !pattern.trim())) {
			return 'Each custom regex guard needs at least one pattern.';
		}
		if (guard.kind === 'webhook' && !guard.target.trim()) return 'Webhook guards require a target.';
		if (
			guard.kind === 'bedrockGuardrails' &&
			(!guard.guardrailIdentifier.trim() || !guard.guardrailVersion.trim() || !guard.region.trim())
		)
			return 'Bedrock guardrails require identifier, version, and region.';
		if (guard.kind === 'googleModelArmor' && (!guard.templateId.trim() || !guard.projectId.trim()))
			return 'Google Model Armor requires template ID and project ID.';
		if (guard.kind === 'azureContentSafety' && !guard.endpoint.trim())
			return 'Azure Content Safety requires an endpoint.';
		if (
			guard.kind === 'azureContentSafety' &&
			guard.severityThreshold.trim() &&
			(!Number.isInteger(Number(guard.severityThreshold)) ||
				Number(guard.severityThreshold) < 0 ||
				Number(guard.severityThreshold) > 6)
		) {
			return 'Azure severity threshold must be an integer from 0 to 6.';
		}
		if (
			guard.rejectionStatus.trim() &&
			(!Number.isInteger(Number(guard.rejectionStatus)) ||
				Number(guard.rejectionStatus) < 100 ||
				Number(guard.rejectionStatus) > 599)
		) {
			return 'Rejection status must be a valid HTTP status code.';
		}
	}
	return null;
}

function valueRecord(value: unknown): Record<string, unknown> {
	return value && typeof value === 'object' && !Array.isArray(value)
		? (value as Record<string, unknown>)
		: {};
}

function targetToHost(value: unknown) {
	const target = valueRecord(value);
	if (typeof target.host === 'string') return target.host;
	if (typeof target.backend === 'string') return target.backend;
	return '';
}

function commaList(value: string) {
	const items = value
		.split(',')
		.map(item => item.trim())
		.filter(Boolean);
	return items.length ? items : undefined;
}

function guardKindLabel(kind: GuardDraft['kind']) {
	if (kind === 'unsupported') return 'Unsupported guard';
	return requestGuardKinds.find(item => item.value === kind)?.label ?? kind;
}

function guardKindIcon(kind: GuardDraft['kind']) {
	if (kind === 'unsupported') return <Braces size={16} />;
	return requestGuardKinds.find(item => item.value === kind)?.icon ?? <ShieldCheck size={16} />;
}

function guardTypeHelp(phase: GuardPhase, help: SchemaHelp) {
	return help.definition(
		phase === 'request' ? 'RequestGuard' : 'ResponseGuard',
		'Select the guardrail integration or rule type to apply.'
	);
}

function guardDrawerIndex(value: string | null, phase: GuardPhase, guardCount: number) {
	if (!value) return null;
	const [valuePhase, rawIndex] = value.split(':');
	if (valuePhase !== phase || rawIndex === 'new') return null;
	const index = Number(rawIndex);
	return Number.isInteger(index) && index >= 0 && index < guardCount ? index : null;
}

function guardSummary(guard: GuardDraft) {
	if (guard.kind === 'unsupported')
		return 'Raw guard YAML is preserved. Use Raw Configuration for unsupported edits.';
	const rejection =
		'failureMode' in guard && guard.action === 'audit'
			? ' Audit only.'
			: guard.rejectionStatus.trim()
				? ` Rejects with ${guard.rejectionStatus.trim()}.`
				: '';
	switch (guard.kind) {
		case 'builtin':
			return `${capitalize(guard.action)} ${guard.builtins.length} built-in detector${guard.builtins.length === 1 ? '' : 's'}.${rejection}`;
		case 'regex':
			return `${capitalize(guard.action)} ${guard.patterns.filter(pattern => pattern.trim()).length} regex pattern${guard.patterns.filter(pattern => pattern.trim()).length === 1 ? '' : 's'}.${rejection}`;
		case 'webhook':
			return guard.target.trim()
				? `${guard.target.trim()} · ${guard.failureMode === 'failOpen' ? 'fail open' : 'fail closed'}.${rejection}`
				: `Webhook target not set.${rejection}`;
		case 'openAIModeration':
			return guard.model.trim()
				? `Model ${guard.model.trim()}.${rejection}`
				: `Default moderation model.${rejection}`;
		case 'bedrockGuardrails':
			return (
				[guard.guardrailIdentifier, guard.guardrailVersion, guard.region]
					.filter(Boolean)
					.join(' · ') || 'Bedrock guardrail details not set.'
			);
		case 'googleModelArmor':
			return (
				[guard.templateId, guard.projectId, guard.location].filter(Boolean).join(' · ') ||
				'Model Armor details not set.'
			);
		case 'azureContentSafety':
			return guard.endpoint.trim()
				? `${guard.endpoint.trim()}${guard.detectJailbreak ? ' · jailbreak detection' : ''}.${rejection}`
				: `Azure endpoint not set.${rejection}`;
	}
}

function capitalize(value: string) {
	return value ? value[0].toUpperCase() + value.slice(1) : value;
}
