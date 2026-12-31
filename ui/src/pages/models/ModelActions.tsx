import { Button } from 'antd';
import { Pencil, Play, Trash2 } from 'lucide-react';
import type { ReactNode } from 'react';

import { ButtonLink, Tooltip } from '@/components/Primitives';
import type { Activity } from '@/pages/models/ModelActivity';
import type { LlmModel } from '@/types';
export type Item = {
	key: string;
	name: string;
	subtitle: string;
	group: string;
	providerName: string;
	match: string;
	model?: LlmModel;
	warnings: string[];
	provider: ReactNode;
	source?: string;
	destination: ReactNode;
	option: string;
	stats?: Activity;
	onEdit: () => void;
	onDelete: () => void;
	fileOwned: boolean;
	saving: boolean;
};

export function ModelActions({ item }: { item: Item }) {
	return (
		<div className="inventory-actions">
			<Tooltip content="Open in playground">
				<ButtonLink
					color="default"
					variant="text"
					aria-label="Open in playground"
					icon={<Play size={15} />}
					to="/llm/playground"
					search={{ model: item.option }}
				/>
			</Tooltip>
			<Tooltip content="Edit model">
				<Button
					type="text"
					aria-label="Edit model"
					icon={<Pencil size={15} />}
					onClick={item.onEdit}
				/>
			</Tooltip>
			<Tooltip
				content={item.fileOwned ? 'File-owned models cannot be deleted here' : 'Delete model'}
			>
				<Button
					type="text"
					danger
					aria-label="Delete model"
					icon={<Trash2 size={15} />}
					disabled={item.saving || item.fileOwned}
					onClick={item.onDelete}
				/>
			</Tooltip>
		</div>
	);
}
