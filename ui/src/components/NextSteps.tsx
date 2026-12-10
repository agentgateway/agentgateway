import { Button } from 'antd';
import { BarChart3, BookOpen, Cable, KeyRound, Play, ScrollText } from 'lucide-react';

import { ButtonLink } from '@/components/Primitives';

// Icons match the sidebar entries they open.
const destinations = {
	playground: { to: '/llm/playground', label: 'Chat Playground', icon: Play },
	keys: { to: '/llm/keys', label: 'Virtual API Keys', icon: KeyRound },
	clientSetup: { to: '/llm/client-setup', label: 'Client Setup', icon: Cable },
	mcpPlayground: { to: '/mcp/playground', label: 'Tool Playground', icon: Play },
	logs: { to: '/llm/logs', label: 'Logs', icon: ScrollText },
	analytics: { to: '/llm/analytics', label: 'Analytics', icon: BarChart3 }
} as const;

export type NextStep = keyof typeof destinations;

/** Links to the pages that usually come next, shown after a save. */
export function NextSteps(props: { steps: NextStep[]; docs?: string }) {
	return (
		<div className="next-steps">
			<span>Next:</span>
			{props.steps.map(step => {
				const { to, label, icon: Icon } = destinations[step];
				return (
					<ButtonLink key={step} size="small" icon={<Icon size={14} />} to={to}>
						{label}
					</ButtonLink>
				);
			})}
			{props.docs ? (
				<Button
					size="small"
					type="link"
					icon={<BookOpen size={14} />}
					href={`https://agentgateway.dev/docs/standalone/latest/${props.docs}`}
					target="_blank"
					rel="noreferrer"
				>
					Docs
				</Button>
			) : null}
		</div>
	);
}
