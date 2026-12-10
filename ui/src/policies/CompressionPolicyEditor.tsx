import { Checkbox } from 'antd';
import { GripVertical } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { FieldGroup } from '@/components/Primitives';
import type { Compression, CompressionAlgorithm } from '@/gateway-config';
import { OptionCheckbox } from '@/policies/PolicyFormControls';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

const algorithms: CompressionAlgorithm[] = ['gzip', 'brotli', 'deflate', 'zstd'];

type CodingDraft = { enabled: boolean; algorithms: CompressionAlgorithm[] };

export function CompressionPolicyEditor(props: {
	formId?: string;
	compression: Compression | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (compression: Compression) => void;
}) {
	// A new policy compresses responses, the common case.
	const [compress, setCompress] = useState(() =>
		codingDraft(props.compression ? props.compression.response?.compress : {})
	);
	const [decompress, setDecompress] = useState(() =>
		codingDraft(props.compression?.request?.decompress)
	);
	const merged = useMergedEdits(
		props.compression,
		cleanEmpty({
			response: compress.enabled ? { compress: { algorithms: compress.algorithms } } : undefined,
			request: decompress.enabled
				? { decompress: { algorithms: decompress.algorithms } }
				: undefined
		}) as Compression
	);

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
			<CodingFields
				label="Response"
				title="Compress responses"
				description="Compress textual response bodies using the client's Accept-Encoding."
				tooltip={props.help.field<Compression>('Compression', 'response.compress')}
				hint="Drag to set the preference order, used when the client accepts several equally."
				ordered
				value={compress}
				onChange={setCompress}
			/>
			<CodingFields
				label="Request"
				title="Decompress requests"
				description="Decode request bodies before body-aware route policies and forwarding."
				tooltip={props.help.field<Compression>('Compression', 'request.decompress')}
				hint="Bodies in any other encoding are forwarded untouched."
				value={decompress}
				onChange={setDecompress}
			/>
		</form>
	);
}

function CodingFields(props: {
	label: string;
	title: string;
	description: string;
	tooltip?: string;
	hint: string;
	// Whether the order of the selected algorithms matters.
	ordered?: boolean;
	value: CodingDraft;
	onChange: (value: CodingDraft) => void;
}) {
	const [dragging, setDragging] = useState<CompressionAlgorithm | null>(null);
	const selected = props.value.algorithms;
	const setSelected = (next: CompressionAlgorithm[]) =>
		// At least one algorithm is required.
		next.length ? props.onChange({ ...props.value, algorithms: next }) : undefined;
	const rows = props.ordered
		? [...selected, ...algorithms.filter(algorithm => !selected.includes(algorithm))]
		: algorithms;
	function moveTo(target: CompressionAlgorithm) {
		if (!dragging || dragging === target || !selected.includes(target)) return;
		const next = selected.filter(item => item !== dragging);
		next.splice(selected.indexOf(target), 0, dragging);
		setSelected(next);
	}
	return (
		<FieldGroup label={props.label} tooltip={props.tooltip}>
			<OptionCheckbox
				checked={props.value.enabled}
				onChange={enabled => props.onChange({ ...props.value, enabled })}
				title={props.title}
				description={props.description}
			/>
			{props.value.enabled ? (
				<FieldGroup label="Algorithms" hint={props.hint}>
					<ol className="ordered-choice-list">
						{rows.map(algorithm => {
							const on = selected.includes(algorithm);
							const draggable = Boolean(props.ordered && on && selected.length > 1);
							return (
								<li
									key={algorithm}
									className={`ordered-choice${dragging === algorithm ? ' dragging' : ''}`}
									draggable={draggable}
									onDragStart={() => setDragging(algorithm)}
									onDragEnd={() => setDragging(null)}
									onDragOver={event => {
										event.preventDefault();
										moveTo(algorithm);
									}}
								>
									{props.ordered ? (
										<GripVertical
											size={15}
											className={draggable ? 'drag-handle' : 'drag-handle hidden'}
										/>
									) : null}
									<Checkbox
										checked={on}
										onChange={event =>
											setSelected(
												event.target.checked
													? [...selected, algorithm]
													: selected.filter(item => item !== algorithm)
											)
										}
									>
										{algorithm}
									</Checkbox>
								</li>
							);
						})}
					</ol>
				</FieldGroup>
			) : null}
		</FieldGroup>
	);
}

function codingDraft(
	value: { algorithms?: CompressionAlgorithm[] } | null | undefined
): CodingDraft {
	return { enabled: Boolean(value), algorithms: value?.algorithms ?? ['gzip'] };
}
