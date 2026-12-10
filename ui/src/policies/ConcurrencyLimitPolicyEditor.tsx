import { Button, InputNumber } from 'antd';
import { Layers, Plus, X } from 'lucide-react';
import { useState } from 'react';

import {
	LostFieldsWarning,
	UnsupportedInForm,
	useMergedEdits,
	useRowKeys
} from '@/components/EditorContracts';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { ConcurrencyLimit, LocalPolicyList_ConcurrencyLimit } from '@/gateway-config';
import { AdvancedSettingPanel } from '@/policies/PolicyLayout';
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
	const rows = useRowKeys(rules.length);
	const merged = useMergedEdits(
		initial,
		rules.map(rule => ({
			limit: rule.limit ?? 0,
			...(rule.key.trim() ? { key: rule.key.trim() } : {})
		})) as ConcurrencyLimit[]
	);
	const tip = (path: keyof ConcurrencyLimit) =>
		props.help.field<ConcurrencyLimit>('ConcurrencyLimit', path);
	const patch = (index: number, next: Partial<Rule>) =>
		setRules(rules.map((rule, i) => (i === index ? { ...rule, ...next } : rule)));

	if (initial && !Array.isArray(initial)) {
		return <UnsupportedInForm supports="limits without conditions" />;
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<FieldGroup
				label="Limits"
				hint="A request must fit within every limit. Requests over a limit get a 429."
			>
				<div className="policy-editor-stack">
					{rules.map((rule, index) => (
						<AdvancedSettingPanel
							key={rows.keys[index]}
							icon={<Layers size={17} />}
							title={rule.key.trim() ? `Per ${rule.key.trim()}` : 'Shared'}
							description={
								rule.key.trim()
									? 'Each distinct key value gets its own counter.'
									: 'One counter for all requests.'
							}
							action={
								rules.length > 1 ? (
									<Button
										icon={<X size={15} />}
										onClick={() => {
											rows.remove(index);
											setRules(rules.filter((_, i) => i !== index));
										}}
									>
										Remove
									</Button>
								) : null
							}
						>
							<div className="policy-editor-stack compact">
								<Field
									label="Max in-flight requests"
									tooltip={tip('limit')}
									missing={rule.limit == null}
								>
									<InputNumber
										min={0}
										precision={0}
										value={rule.limit}
										onChange={limit => patch(index, { limit })}
									/>
								</Field>
								<Field label="Key" tooltip={tip('key')}>
									<MiniMonacoEditor
										className="micro"
										language="cel"
										value={rule.key}
										onChange={key => patch(index, { key })}
										placeholder="jwt.sub"
									/>
								</Field>
							</div>
						</AdvancedSettingPanel>
					))}
					<Button
						icon={<Plus size={15} />}
						onClick={() => setRules([...rules, { limit: 10, key: '' }])}
					>
						Add limit
					</Button>
				</div>
			</FieldGroup>
		</form>
	);
}
