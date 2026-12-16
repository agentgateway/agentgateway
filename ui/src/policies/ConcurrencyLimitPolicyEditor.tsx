import { InputNumber } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { Field } from '@/components/Primitives';
import type { ConcurrencyLimit, LocalPolicyList_ConcurrencyLimit } from '@/gateway-config';
import { LimitRules } from '@/policies/LimitRules';
import type { SchemaHelp } from '@/schemaHelp';

type Rule = { limit: number | null; key: string };

export function ConcurrencyLimitPolicyEditor(props: {
	formId?: string;
	concurrencyLimit: LocalPolicyList_ConcurrencyLimit | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (concurrencyLimit: ConcurrencyLimit[]) => void;
}) {
	const initial = props.concurrencyLimit;
	const [rules, setRules] = useState<Rule[]>(
		Array.isArray(initial) && initial.length
			? initial.map(rule => ({ limit: rule.limit, key: rule.key ?? '' }))
			: [{ limit: 100, key: '' }]
	);

	const merged = useMergedEdits(
		initial,
		rules.map(rule => ({
			limit: rule.limit ?? 0,
			...(rule.key.trim() ? { key: rule.key.trim() } : {})
		})) as ConcurrencyLimit[]
	);
	const tip = (path: keyof ConcurrencyLimit) =>
		props.help.field<ConcurrencyLimit>('ConcurrencyLimit', path);
	if (initial && !Array.isArray(initial)) {
		return <UnsupportedInForm supports="limits without conditions" />;
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack concurrency-limits"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<LimitRules
				rules={rules}
				onChange={setRules}
				newRule={{ limit: 10, key: '' }}
				keyTooltip={tip('key')}
			>
				{(rule, patch) => (
					<Field label="Max in-flight requests" tooltip={tip('limit')} missing={rule.limit == null}>
						<InputNumber
							min={0}
							precision={0}
							value={rule.limit}
							onChange={limit => patch({ limit })}
						/>
					</Field>
				)}
			</LimitRules>
			<small className="muted">Requests that exceed any limit receive HTTP 429.</small>
		</form>
	);
}
