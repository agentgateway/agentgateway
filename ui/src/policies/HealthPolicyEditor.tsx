import { Input, InputNumber } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { LocalEviction, LocalHealthPolicy } from '@/gateway-config';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

export function HealthPolicyEditor(props: {
	formId?: string;
	health: LocalHealthPolicy | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (health: LocalHealthPolicy) => void;
}) {
	const [health, setHealth] = useState<LocalHealthPolicy>(props.health ?? {});
	const merged = useMergedEdits(props.health, cleanEmpty(health) as LocalHealthPolicy);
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
			<HealthFields health={health} help={props.help} onChange={setHealth} />
		</form>
	);
}

export function HealthFields(props: {
	health: LocalHealthPolicy | null | undefined;
	help: SchemaHelp;
	onChange: (value: LocalHealthPolicy) => void;
}) {
	const health = props.health ?? {};
	const eviction = health.eviction ?? {};

	function patchHealth(value: Partial<LocalHealthPolicy>) {
		props.onChange({ ...health, ...value });
	}

	function patchEviction(value: Partial<LocalEviction>) {
		patchHealth({ eviction: { ...eviction, ...value } });
	}

	return (
		<div className="policy-editor-stack compact">
			<FieldGroup
				label="Unhealthy expression"
				tooltip={props.help.field<LocalHealthPolicy>('LocalHealthPolicy', 'unhealthyExpression')}
				hint="Leave empty to use default 5xx and connection failure handling."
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
					label="Eviction duration"
					tooltip={props.help.field<LocalEviction>('LocalEviction', 'duration')}
				>
					<Input
						value={eviction.duration ?? ''}
						onChange={event => patchEviction({ duration: event.target.value || null })}
						placeholder="30s"
					/>
				</Field>
				<Field
					label="Consecutive failures"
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
					label="Health threshold"
					tooltip={props.help.field<LocalEviction>('LocalEviction', 'healthThreshold')}
				>
					<InputNumber
						value={eviction.healthThreshold ?? null}
						onChange={value => patchEviction({ healthThreshold: value })}
						placeholder="0.5"
					/>
				</Field>
				<Field
					label="Restore health"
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
