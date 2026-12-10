import { Input } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { DelayPolicy } from '@/gateway-config';
import type { SchemaHelp } from '@/schemaHelp';

type Mode = 'fixed' | 'expression';

const durationPattern = /^(\d+(\.\d+)?(ns|us|µs|ms|s|m|h))+$/;

export function DelayPolicyEditor(props: {
	formId?: string;
	delay: DelayPolicy | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (delay: DelayPolicy) => void;
}) {
	const initial = props.delay?.duration ?? '';
	const [mode, setMode] = useState<Mode>(
		!initial || durationPattern.test(initial.trim()) ? 'fixed' : 'expression'
	);
	const [fixed, setFixed] = useState(mode === 'fixed' ? initial : '');
	const [expression, setExpression] = useState(mode === 'expression' ? initial : '');
	const duration = (mode === 'fixed' ? fixed : expression).trim();
	const merged = useMergedEdits(props.delay, { duration } as DelayPolicy);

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
				label="Delay"
				path="duration"
				tooltip={props.help.field<DelayPolicy>('DelayPolicy', 'duration')}
				missing={!duration}
				hint={
					mode === 'fixed'
						? 'Added before every request is forwarded.'
						: 'Returns a duration, or a number of milliseconds. A result of zero or less adds no delay.'
				}
			>
				<div className="policy-editor-stack compact">
					<SegmentedControl<Mode>
						ariaLabel="Delay"
						value={mode}
						options={[
							{ value: 'fixed', label: 'Fixed' },
							{ value: 'expression', label: 'CEL expression' }
						]}
						onChange={setMode}
					/>
					{mode === 'fixed' ? (
						<Input
							aria-label="Fixed delay"
							value={fixed}
							onChange={event => setFixed(event.target.value)}
							placeholder="2s"
						/>
					) : (
						<MiniMonacoEditor
							className="micro"
							language="cel"
							value={expression}
							onChange={setExpression}
							placeholder="random() < 0.1 ? 500 : 0"
						/>
					)}
				</div>
			</FieldGroup>
		</form>
	);
}
