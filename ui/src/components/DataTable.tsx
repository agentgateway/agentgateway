import { Table, type TableProps } from 'antd';

/**
 * An antd Table whose rows become cards on narrow windows. The first column heads the card, a
 * `.row-actions` cell sits in its corner, and the others pair up under their column titles.
 * `className: 'wide'` gives a column the card's full width.
 */
export function DataTable<T extends object>({ columns, className, ...props }: TableProps<T>) {
	return (
		<Table<T>
			{...props}
			className={className ? `data-table ${className}` : 'data-table'}
			columns={columns?.map(column =>
				// antd finds the expand column by identity.
				column === Table.EXPAND_COLUMN
					? column
					: {
							...column,
							onCell: (row: T, index?: number) => ({
								...column.onCell?.(row, index),
								...(typeof column.title === 'string' ? { 'data-label': column.title } : {})
							})
						}
			)}
		/>
	);
}
