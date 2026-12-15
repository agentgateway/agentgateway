import { Button } from 'antd';
import { Plus, Trash2 } from 'lucide-react';
import type { ReactNode } from 'react';

import { useRowKeys } from '@/components/EditorContracts';
import { Tooltip } from '@/components/Primitives';

export function InlineRows<T>(props: {
	value: T[];
	empty: T;
	addLabel: string;
	actions?: ReactNode;
	deleteLabel: string;
	onChange: (value: T[]) => void;
	rowClass?: (row: T) => string;
	children: (row: T, update: (next: T) => void) => ReactNode;
}) {
	const rows = props.value.length ? props.value : [props.empty];
	const keys = useRowKeys(rows.length);
	return (
		<div className="policy-field-list">
			{rows.map((row, index) => (
				<div className={props.rowClass?.(row) ?? 'policy-field-row'} key={keys.keys[index]}>
					{props.children(row, next =>
						props.onChange(rows.map((item, i) => (i === index ? next : item)))
					)}
					<Tooltip content={props.deleteLabel}>
						<Button
							type="text"
							danger
							disabled={!props.value.length}
							aria-label={props.deleteLabel}
							icon={<Trash2 size={15} />}
							onClick={() => {
								keys.remove(index);
								props.onChange(rows.filter((_, i) => i !== index));
							}}
						/>
					</Tooltip>
				</div>
			))}
			<div className="policy-field-actions">
				<Button
					type="link"
					size="small"
					icon={<Plus size={14} />}
					onClick={() => props.onChange([...rows, props.empty])}
				>
					{props.addLabel}
				</Button>
				{props.actions}
			</div>
		</div>
	);
}
