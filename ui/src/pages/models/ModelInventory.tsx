import { Input } from 'antd';
import { Search, TriangleAlert } from 'lucide-react';
import { type ReactNode, useState } from 'react';

import { Tooltip } from '@/components/Primitives';
import { type Item, ModelActions } from '@/pages/models/ModelActions';
import { ModelActivity } from '@/pages/models/ModelActivity';
import '@/pages/models/ModelInventory.css';

function policies(item: Item) {
	const model = item.model;
	if (!model) return '—';
	return (
		[
			model.authorization && 'Authorization',
			model.health && 'Health',
			model.promptCaching && 'Prompt caching',
			model.defaults && Object.keys(model.defaults).length && 'Defaults',
			model.overrides && Object.keys(model.overrides).length && 'Overrides',
			Object.keys(model.transformation ?? {}).some(key => key !== 'model') && 'Transformation',
			Object.keys(model.finalTransformation ?? {}).length && 'Final transformation',
			model.requestTransformation && 'Request transformation',
			model.requestHeaders && 'Request headers',
			model.responseHeaders && 'Response headers'
		]
			.filter(Boolean)
			.join(', ') || '—'
	);
}

type UnassignedProvider = {
	name: string;
	badge: ReactNode;
	source?: string;
	destination?: string | null;
	add: ReactNode;
	remove: ReactNode;
};
export function ModelInventory({
	items,
	traffic,
	unassigned
}: {
	items: Item[];
	traffic: boolean;
	unassigned: UnassignedProvider[];
}) {
	const [search, setSearch] = useState('');
	const query = search.trim().toLowerCase();
	const groups = new Map<string, Item[]>();
	for (const item of items) {
		if (
			![item.name, item.subtitle, item.providerName].some(value =>
				value.toLowerCase().includes(query)
			)
		)
			continue;
		const group = groups.get(item.group);
		if (group) group.push(item);
		else groups.set(item.group, [item]);
	}
	const available = unassigned.filter(p => p.name.toLowerCase().includes(query));
	const hybrid = Boolean(items[0]?.source || unassigned[0]?.source);
	const showPolicy = items.some(item => policies(item) !== '—');
	return (
		<>
			<Input
				className="inventory-search"
				allowClear
				prefix={<Search size={15} />}
				aria-label="Search models"
				placeholder="Search models or providers"
				value={search}
				onChange={event => setSearch(event.target.value)}
			/>
			{groups.size === 0 && !available.length ? (
				<div className="empty-inline">No matching models or providers.</div>
			) : (
				<div className="table-wrap model-inventory">
					<table>
						<thead>
							<tr>
								<th>Provider</th>
								<th>Model</th>
								{hybrid && <th>Source</th>}
								<th>Outgoing model</th>
								{showPolicy && <th>Policies</th>}
								{traffic && <th>Last 24h</th>}
								<th aria-label="Actions" />
							</tr>
						</thead>
						{Array.from(groups, ([group, rows]) => (
							<tbody key={group}>
								{rows.map((item, index) => (
									<tr key={item.key}>
										{index === 0 && (
											<th scope="rowgroup" rowSpan={rows.length}>
												{item.provider}
											</th>
										)}
										<td>
											<div className="inventory-name">
												<button type="button" onClick={item.onEdit}>
													{item.name}
												</button>
												{item.warnings.length > 0 && (
													<Tooltip content={item.warnings.join(' ')}>
														<TriangleAlert size={15} aria-label="Model warnings" />
													</Tooltip>
												)}
											</div>
											{item.subtitle && <div className="model-name-pattern">{item.subtitle}</div>}
										</td>
										{hybrid && <td className="inventory-source">{item.source}</td>}
										<td className="inventory-destination">{item.destination}</td>
										{showPolicy && <td className="inventory-policies">{policies(item)}</td>}
										{traffic && (
											<td className="inventory-traffic">
												<ModelActivity name={item.match} data={item.stats} />
											</td>
										)}
										<td>
											<ModelActions item={item} />
										</td>
									</tr>
								))}
							</tbody>
						))}
						{available.map(provider => (
							<tbody key={`unused:${provider.name}`}>
								<tr>
									<th scope="row">{provider.badge}</th>
									<td>{provider.add}</td>
									{hybrid && <td className="inventory-source">{provider.source}</td>}
									<td className="inventory-destination">{provider.destination || '—'}</td>
									{showPolicy && <td className="inventory-policies" />}
									{traffic && <td className="inventory-traffic" />}
									<td>
										<div className="inventory-actions">{provider.remove}</div>
									</td>
								</tr>
							</tbody>
						))}
					</table>
				</div>
			)}
		</>
	);
}
