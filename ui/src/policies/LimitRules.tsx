import { Button, Input } from 'antd';
import { Plus, Trash2 } from 'lucide-react';
import type { ReactNode } from 'react';

import { useRowKeys } from '@/components/EditorContracts';
import { Field } from '@/components/Primitives';
import { celInput } from '@/policies/TransformationFields';

export function LimitRules<T extends { key: string }>(props: {
	rules: T[];
	onChange: (rules: T[]) => void;
	newRule: T;
	keyTooltip?: string;
	children: (rule: T, patch: (next: Partial<T>) => void) => ReactNode;
}) {
	const rows = useRowKeys(props.rules.length);
	return (
		<div className="limit-rules">
			{props.rules.map((rule, index) => {
				const update = (next: T) =>
					props.onChange(props.rules.map((item, i) => (i === index ? next : item)));
				return (
					<div className="limit-rule" key={rows.keys[index]}>
						{props.rules.length > 1 && (
							<div className="limit-rule-header">
								<strong>Limit {index + 1}</strong>
								<Button
									type="text"
									danger
									size="small"
									aria-label={`Remove limit ${index + 1}`}
									icon={<Trash2 size={15} />}
									onClick={() => {
										rows.remove(index);
										props.onChange(props.rules.filter((_, i) => i !== index));
									}}
								/>
							</div>
						)}
						{props.children(rule, next => update({ ...rule, ...next }))}
						<Field label="Group by (CEL)" tooltip={props.keyTooltip}>
							<Input.TextArea
								{...celInput}
								aria-label="Group by (CEL)"
								placeholder="Shared across all requests"
								value={rule.key}
								onChange={event => update({ ...rule, key: event.target.value })}
							/>
						</Field>
					</div>
				);
			})}
			<Button
				type="link"
				size="small"
				icon={<Plus size={14} />}
				onClick={() => props.onChange([...props.rules, props.newRule])}
			>
				Add limit
			</Button>
		</div>
	);
}
