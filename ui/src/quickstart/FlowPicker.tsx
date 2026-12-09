import { ChevronRight } from 'lucide-react';

import { flows } from '@/quickstart/flows';
import { type FlowId, flowIds, flowProgress, type QuickstartState } from '@/quickstart/state';

/** One card per flow, with its progress and the action that continues it. */
export function FlowPicker(props: { state: QuickstartState; onOpen: (flow: FlowId) => void }) {
	return (
		<div className="qs-flow-grid">
			{flowIds.map(id => {
				const flow = flows[id];
				const Icon = flow.icon;
				const progress = flowProgress(props.state, id);
				const status =
					progress.status === 'new'
						? 'Not started'
						: progress.status === 'done'
							? 'Completed'
							: `Step ${progress.index + 1} of ${progress.total}`;
				const action =
					progress.status === 'new' ? 'Start' : progress.status === 'done' ? 'Review' : 'Resume';
				return (
					<button
						type="button"
						key={id}
						className="qs-flow-card"
						aria-label={`${action} ${flow.title}`}
						onClick={() => props.onOpen(id)}
					>
						<span className="qs-flow-icon">
							<Icon size={20} />
						</span>
						<span className="qs-flow-text">
							<strong>{flow.title}</strong>
							<span>{flow.description}</span>
							<span className={`qs-flow-status ${progress.status}`}>
								{status} · {action}
							</span>
						</span>
						<ChevronRight className="qs-chevron" size={18} />
					</button>
				);
			})}
		</div>
	);
}
