import { Input, InputNumber } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { Field, FieldGroup } from '@/components/Primitives';
import type { RateLimitSpec } from '@/gateway-config';
import { tr } from '@/i18n';
import type { LocalRateLimitConfig, LocalRateLimitDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

export function LocalRateLimitPolicyEditor(props: {
	formId?: string;
	localRateLimit: LocalRateLimitConfig | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (rateLimit: LocalRateLimitDraft) => void;
}) {
	const first = Array.isArray(props.localRateLimit) ? props.localRateLimit[0] : undefined;
	const [type, setType] = useState(first?.type ?? 'requests');
	const [maxTokens, setMaxTokens] = useState(String(first?.maxTokens ?? 100));
	const [tokensPerFill, setTokensPerFill] = useState(String(first?.tokensPerFill ?? 100));
	const [fillInterval, setFillInterval] = useState(first?.fillInterval ?? '60s');
	const preview = [
		{
			type,
			fillInterval,
			maxTokens: Number(maxTokens),
			tokensPerFill: Number(tokensPerFill)
		}
	] as LocalRateLimitDraft;
	const merged = useMergedEdits(props.localRateLimit, preview);

	if (
		props.localRateLimit &&
		(!Array.isArray(props.localRateLimit) || props.localRateLimit.length > 1)
	) {
		return <UnsupportedInForm supports={tr('policies.localRateLimit.unsupportedConditional')} />;
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				if (!fillInterval.trim()) return;
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<div className="form-grid">
				<FieldGroup
					label={tr('policies.localRateLimit.limitType')}
					tooltip={props.help.field<RateLimitSpec>('RateLimitSpec', 'type')}
				>
					<EnumSelector
						ariaLabel={tr('policies.localRateLimit.limitType')}
						value={type}
						options={[
							{
								value: 'requests',
								label: tr('policies.rateLimit.typeRequests'),
								description: tr('policies.rateLimit.typeRequestsDescription')
							},
							{
								value: 'tokens',
								label: tr('policies.rateLimit.typeTokens'),
								description: tr('policies.rateLimit.typeTokensDescription')
							}
						]}
						schema={props.help.node(['$defs', 'RateLimitSpec', 'properties', 'type'])}
						onChange={setType}
					/>
				</FieldGroup>
				<Field
					label={tr('policies.localRateLimit.fillInterval')}
					tooltip={props.help.field<RateLimitSpec>('RateLimitSpec', 'fillInterval')}
				>
					<Input
						value={fillInterval}
						onChange={event => setFillInterval(event.target.value)}
						placeholder="60s"
					/>
				</Field>
				<Field
					label={tr('policies.localRateLimit.maxTokens')}
					tooltip={props.help.field<RateLimitSpec>('RateLimitSpec', 'maxTokens')}
				>
					<InputNumber
						value={maxTokens === '' ? null : Number(maxTokens)}
						onChange={value => setMaxTokens(value == null ? '' : String(value))}
					/>
				</Field>
				<Field
					label={tr('policies.localRateLimit.tokensPerFill')}
					tooltip={props.help.field<RateLimitSpec>('RateLimitSpec', 'tokensPerFill')}
				>
					<InputNumber
						value={tokensPerFill === '' ? null : Number(tokensPerFill)}
						onChange={value => setTokensPerFill(value == null ? '' : String(value))}
					/>
				</Field>
			</div>
		</form>
	);
}
