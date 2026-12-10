import { Checkbox, Input, InputNumber } from 'antd';

import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type {
	HeaderModifier,
	LocalEviction,
	LocalHealthPolicy,
	PromptCachingConfig
} from '@/gateway-config';
import { tr } from '@/i18n';
import { ListEditor } from '@/policies/ListEditor';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import type { SchemaHelp } from '@/schemaHelp';
import type { LlmModel } from '@/types';

export function HealthPolicyEditor(props: {
	health: LlmModel['health'] | null | undefined;
	help: SchemaHelp;
	onChange: (value: LlmModel['health'] | null) => void;
}) {
	const health = props.health ?? {};
	const eviction = health.eviction ?? {};

	function patchHealth(value: Partial<NonNullable<LlmModel['health']>>) {
		props.onChange({ ...health, ...value });
	}

	function patchEviction(value: Partial<NonNullable<NonNullable<LlmModel['health']>['eviction']>>) {
		patchHealth({ eviction: { ...eviction, ...value } });
	}

	return (
		<div className="policy-editor-stack compact">
			<FieldGroup
				label={tr('models.policyEditors.health.unhealthyExpression')}
				tooltip={props.help.field<LocalHealthPolicy>('LocalHealthPolicy', 'unhealthyExpression')}
				hint={tr('models.policyEditors.health.unhealthyExpressionHint')}
			>
				<MiniMonacoEditor
					language="cel"
					value={health.unhealthyExpression ?? ''}
					onChange={value => patchHealth({ unhealthyExpression: value || null })}
					placeholder="response.code >= 500"
				/>
			</FieldGroup>
			<div className="form-grid">
				<Field
					label={tr('models.policyEditors.health.evictionDuration')}
					tooltip={props.help.field<LocalEviction>('LocalEviction', 'duration')}
				>
					<Input
						value={eviction.duration ?? ''}
						onChange={event => patchEviction({ duration: event.target.value || null })}
						placeholder="30s"
					/>
				</Field>
				<Field
					label={tr('models.policyEditors.health.consecutiveFailures')}
					tooltip={props.help.field<LocalEviction>('LocalEviction', 'consecutiveFailures')}
				>
					<InputNumber
						min={1}
						value={eviction.consecutiveFailures ?? null}
						onChange={value => patchEviction({ consecutiveFailures: value })}
						placeholder="3"
					/>
				</Field>
				<Field
					label={tr('models.policyEditors.health.healthThreshold')}
					tooltip={props.help.field<LocalEviction>('LocalEviction', 'healthThreshold')}
				>
					<InputNumber
						value={eviction.healthThreshold ?? null}
						onChange={value => patchEviction({ healthThreshold: value })}
						placeholder="0.5"
					/>
				</Field>
				<Field
					label={tr('models.policyEditors.health.restoreHealth')}
					tooltip={props.help.field<LocalEviction>('LocalEviction', 'restoreHealth')}
				>
					<InputNumber
						value={eviction.restoreHealth ?? null}
						onChange={value => patchEviction({ restoreHealth: value })}
						placeholder="1"
					/>
				</Field>
			</div>
		</div>
	);
}

export function YamlMappingEditor(props: {
	label: string;
	tooltip?: string;
	value: string;
	placeholder: string;
	onChange: (value: string) => void;
}) {
	return (
		<FieldGroup label={props.label} tooltip={props.tooltip}>
			<MiniMonacoEditor
				language="yaml"
				value={props.value}
				onChange={props.onChange}
				placeholder={props.placeholder}
			/>
		</FieldGroup>
	);
}

export function HeaderModifierEditor(props: {
	value: LlmModel['requestHeaders'] | LlmModel['responseHeaders'] | null | undefined;
	help: SchemaHelp;
	kind?: 'request' | 'response';
	onChange: (value: LlmModel['requestHeaders'] | null) => void;
}) {
	const value = props.value ?? {};
	const addLabel =
		props.kind === 'request'
			? tr('models.policyEditors.headers.addRequestHeaders')
			: props.kind === 'response'
				? tr('models.policyEditors.headers.addResponseHeaders')
				: tr('models.policyEditors.headers.addHeaders');
	const setLabel =
		props.kind === 'request'
			? tr('models.policyEditors.headers.setRequestHeaders')
			: props.kind === 'response'
				? tr('models.policyEditors.headers.setResponseHeaders')
				: tr('models.policyEditors.headers.setHeaders');
	const removeLabel =
		props.kind === 'request'
			? tr('models.policyEditors.headers.removeRequestHeaders')
			: props.kind === 'response'
				? tr('models.policyEditors.headers.removeResponseHeaders')
				: tr('models.policyEditors.headers.removeHeaders');
	return (
		<div className="policy-editor-stack compact">
			<KeyValueEditor
				label={addLabel}
				tooltip={props.help.field<HeaderModifier>('HeaderModifier', 'add')}
				values={value.add ?? {}}
				keyPlaceholder="x-header"
				valuePlaceholder={tr('schema.value')}
				onChange={add => props.onChange({ ...value, add })}
			/>
			<KeyValueEditor
				label={setLabel}
				tooltip={props.help.field<HeaderModifier>('HeaderModifier', 'set')}
				values={value.set ?? {}}
				keyPlaceholder="x-header"
				valuePlaceholder={tr('schema.value')}
				onChange={set => props.onChange({ ...value, set })}
			/>
			<ListEditor
				label={removeLabel}
				tooltip={props.help.field<HeaderModifier>('HeaderModifier', 'remove')}
				values={value.remove ?? []}
				placeholder="x-header"
				onChange={remove => props.onChange({ ...value, remove })}
			/>
		</div>
	);
}

export function PromptCachingEditor(props: {
	value: LlmModel['promptCaching'] | null | undefined;
	help: SchemaHelp;
	onChange: (value: LlmModel['promptCaching'] | null) => void;
}) {
	const value = props.value ?? {};

	function patch(next: Partial<NonNullable<LlmModel['promptCaching']>>) {
		props.onChange({ ...value, ...next });
	}

	const cacheOptions = [
		['cacheSystem', tr('models.policyEditors.promptCaching.systemPrompt')],
		['cacheMessages', tr('models.policyEditors.promptCaching.messages')],
		['cacheTools', tr('models.policyEditors.promptCaching.tools')]
	] as const;

	return (
		<div className="policy-editor-stack compact">
			<div className="form-grid">
				{cacheOptions.map(([key, label]) => (
					<Checkbox
						key={key}
						className="prompt-cache-option"
						checked={Boolean(value[key])}
						onChange={event => patch({ [key]: event.target.checked || undefined })}
					>
						<strong>{label}</strong>
						<small>{props.help.field<PromptCachingConfig>('PromptCachingConfig', key)}</small>
					</Checkbox>
				))}
			</div>
			<div className="form-grid">
				<Field
					label={tr('models.policyEditors.promptCaching.minTokens')}
					tooltip={props.help.field<PromptCachingConfig>('PromptCachingConfig', 'minTokens')}
				>
					<InputNumber
						value={value.minTokens ?? null}
						onChange={minTokens => patch({ minTokens })}
						placeholder="1024"
					/>
				</Field>
				<Field
					label={tr('models.policyEditors.promptCaching.messageOffset')}
					tooltip={props.help.field<PromptCachingConfig>(
						'PromptCachingConfig',
						'cacheMessageOffset'
					)}
				>
					<InputNumber
						value={value.cacheMessageOffset ?? null}
						onChange={offset => patch({ cacheMessageOffset: offset ?? undefined })}
						placeholder="0"
					/>
				</Field>
			</div>
		</div>
	);
}

export function healthSummary(health: LlmModel['health'] | null | undefined) {
	if (!health) return tr('models.policyEditors.health.noneConfigured');
	const parts = [
		health.unhealthyExpression ? tr('models.policyEditors.health.customExpression') : null,
		health.eviction?.duration
			? tr('models.policyEditors.health.evictDuration', {
					duration: health.eviction.duration
				})
			: null,
		health.eviction?.consecutiveFailures
			? tr('models.policyEditors.health.failureCount', {
					count: health.eviction.consecutiveFailures
				})
			: null
	].filter(Boolean);
	return (
		parts.join(tr('models.listSeparator')) || tr('models.policyEditors.health.defaultConfigured')
	);
}

export function headerModifierSummary(
	value: LlmModel['requestHeaders'] | LlmModel['responseHeaders'] | null | undefined,
	label: 'request' | 'response'
) {
	const count =
		Object.keys(value?.add ?? {}).length +
		Object.keys(value?.set ?? {}).length +
		(value?.remove?.length ?? 0);
	if (count === 0) {
		return label === 'request'
			? tr('models.policyEditors.headers.noRequestHeaderChanges')
			: tr('models.policyEditors.headers.noResponseHeaderChanges');
	}
	return tr('models.policyEditors.headers.headerChangesConfigured', { count });
}

export function promptCachingSummary(value: LlmModel['promptCaching'] | null | undefined) {
	if (!value) return tr('models.policyEditors.promptCaching.noneConfigured');
	const scopes = [
		value.cacheSystem ? tr('models.policyEditors.promptCaching.scopeSystem') : null,
		value.cacheMessages ? tr('models.policyEditors.promptCaching.scopeMessages') : null,
		value.cacheTools ? tr('models.policyEditors.promptCaching.scopeTools') : null
	].filter(Boolean);
	return scopes.length
		? tr('models.policyEditors.promptCaching.cacheScopes', {
				scopes: scopes.join(tr('models.listSeparator'))
			})
		: tr('models.policyEditors.promptCaching.configured');
}
