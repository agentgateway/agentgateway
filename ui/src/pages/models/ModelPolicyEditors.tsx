import { Checkbox, InputNumber } from 'antd';

import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { PromptCachingConfig } from '@/gateway-config';
import type { HeaderRow } from '@/policies/TransformationFields';
import type { SchemaHelp } from '@/schemaHelp';
import type { LlmModel } from '@/types';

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

export function PromptCachingEditor(props: {
	value: LlmModel['promptCaching'] | null | undefined;
	help: SchemaHelp;
	onChange: (value: LlmModel['promptCaching'] | null) => void;
}) {
	const value = props.value ?? {};

	function patch(next: Partial<NonNullable<LlmModel['promptCaching']>>) {
		props.onChange({ ...value, ...next });
	}

	return (
		<div className="policy-editor-stack compact">
			<div className="form-grid">
				{(
					[
						['cacheSystem', 'System prompt'],
						['cacheMessages', 'Messages'],
						['cacheTools', 'Tools']
					] as const
				).map(([key, label]) => (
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
					label="Minimum tokens"
					tooltip={props.help.field<PromptCachingConfig>('PromptCachingConfig', 'minTokens')}
				>
					<InputNumber
						value={value.minTokens ?? null}
						onChange={minTokens => patch({ minTokens })}
						placeholder="1024"
					/>
				</Field>
				<Field
					label="Message offset"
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
	if (!health) return;
	const parts = [
		health.unhealthyExpression ? 'custom expression' : null,
		health.eviction?.duration ? `evict ${health.eviction.duration}` : null,
		health.eviction?.consecutiveFailures ? `${health.eviction.consecutiveFailures} failures` : null
	].filter(Boolean);
	return parts.join(', ') || 'Default unhealthy detection configured';
}

export function headerModifierSummary(rows: HeaderRow[]) {
	const count = rows.filter(row => row.name.trim()).length;
	if (!count) return;
	return `${count} ${count === 1 ? 'header change' : 'header changes'} configured`;
}

export function promptCachingSummary(value: LlmModel['promptCaching'] | null | undefined) {
	if (!value) return;
	const scopes = [
		value.cacheSystem ? 'system' : null,
		value.cacheMessages ? 'messages' : null,
		value.cacheTools ? 'tools' : null
	].filter(Boolean);
	return scopes.length ? `Cache ${scopes.join(', ')}` : 'Prompt caching configured';
}
