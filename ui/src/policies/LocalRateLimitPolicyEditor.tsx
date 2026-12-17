import { InputNumber } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { FreeformCombobox } from '@/components/FreeformCombobox';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { RateLimitSpec } from '@/gateway-config';
import { LimitRules } from '@/policies/LimitRules';
import { rateLimitFieldLabels } from '@/policies/rateLimitLabels';
import type { LocalRateLimitConfig, LocalRateLimitDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

const defaults = {
	type: 'requests' as const,
	maxTokens: 100,
	tokensPerFill: 100,
	fillInterval: '60s',
	key: ''
};
type Rule = {
	type: 'requests' | 'tokens';
	maxTokens: number | null;
	tokensPerFill: number | null;
	fillInterval: string;
	key: string;
};

export function LocalRateLimitPolicyEditor(props: {
	formId?: string;
	localRateLimit: LocalRateLimitConfig | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (rateLimit: LocalRateLimitDraft) => void;
}) {
	const initial = props.localRateLimit;
	const [rules, setRules] = useState<Rule[]>(() =>
		Array.isArray(initial) && initial.length
			? initial.map(rule => ({
					type: rule.type ?? defaults.type,
					maxTokens: rule.maxTokens ?? defaults.maxTokens,
					tokensPerFill: rule.tokensPerFill ?? defaults.tokensPerFill,
					fillInterval: rule.fillInterval ?? '',
					key: rule.key ?? ''
				}))
			: [defaults]
	);
	const preview: LocalRateLimitDraft = rules.map(rule => ({
		type: rule.type,
		fillInterval: rule.fillInterval.trim(),
		maxTokens: rule.maxTokens ?? undefined,
		tokensPerFill: rule.tokensPerFill ?? undefined,
		...(rule.key.trim() ? { key: rule.key.trim() } : {})
	}));
	const merged = useMergedEdits(initial, preview);
	if (initial && !Array.isArray(initial))
		return <UnsupportedInForm supports="rate limits without conditions" />;
	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				if (rules.some(rule => !rule.fillInterval.trim())) return;
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<LimitRules
				rules={rules}
				onChange={setRules}
				newRule={defaults}
				keyTooltip={props.help.field<RateLimitSpec>('RateLimitSpec', 'key')}
			>
				{(rule, patch) => {
					const labels = rateLimitFieldLabels(rule.type);
					return (
						<>
							<FieldGroup
								label="Count"
								tooltip={props.help.field<RateLimitSpec>('RateLimitSpec', 'type')}
							>
								<SegmentedControl
									ariaLabel="Count"
									value={rule.type}
									options={[
										{ value: 'requests', label: 'Requests' },
										{ value: 'tokens', label: 'Tokens' }
									]}
									onChange={type => patch({ type })}
								/>
							</FieldGroup>
							<div className="form-grid three">
								<Field label={labels.max} tooltip={labels.maxHelp}>
									<InputNumber
										min={0}
										precision={0}
										value={rule.maxTokens}
										onChange={maxTokens => patch({ maxTokens })}
									/>
								</Field>
								<Field label={labels.perFill} tooltip={labels.perFillHelp}>
									<InputNumber
										min={0}
										precision={0}
										value={rule.tokensPerFill}
										onChange={tokensPerFill => patch({ tokensPerFill })}
									/>
								</Field>
								<Field
									label="Fill interval"
									missing={!rule.fillInterval.trim()}
									tooltip={props.help.field<RateLimitSpec>('RateLimitSpec', 'fillInterval')}
								>
									<FreeformCombobox
										ariaLabel="Fill interval"
										value={rule.fillInterval}
										onChange={fillInterval => patch({ fillInterval })}
										options={['1s', '10s', '30s', '60s', '5m', '1h']}
										placeholder="60s"
									/>
								</Field>
							</div>
						</>
					);
				}}
			</LimitRules>
		</form>
	);
}
