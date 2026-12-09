import { Button } from 'antd';
import { ChevronRight, Rocket } from 'lucide-react';
import { type ReactNode, useState } from 'react';

import logoDark from '@/assets/agw-dark.svg';
import logoLight from '@/assets/agw-light.svg';
import { ButtonLink } from '@/components/Primitives';
import { docsBase, flows } from '@/quickstart/flows';
import { flowIds, resolveStep } from '@/quickstart/state';
import { useQuickstartState } from '@/quickstart/store';
import '@/styles/quickstart.css';

const links = [
	{ label: 'Docs', href: docsBase },
	{ label: 'GitHub', href: 'https://github.com/agentgateway/agentgateway' },
	{ label: 'Community', href: 'https://discord.gg/BdJpzaPjHv' }
];

/** First-run welcome on Home: a way into each flow, or the manual setup it replaces. */
export function QuickstartWelcome(props: { manualSetup: ReactNode }) {
	const state = useQuickstartState();
	const [manual, setManual] = useState(false);
	return (
		<div className="qs-welcome">
			<section className="qs-welcome-banner" aria-labelledby="qs-welcome-title">
				<img className="brand-logo brand-logo-light qs-welcome-logo" src={logoLight} alt="" />
				<img className="brand-logo brand-logo-dark qs-welcome-logo" src={logoDark} alt="" />
				<h2 id="qs-welcome-title">Welcome to agentgateway!</h2>
				<p>Pick a flow. Create each piece with one click. Then send a request and watch it land.</p>
				<div className="qs-welcome-actions">
					<ButtonLink
						to="/quickstart"
						color="primary"
						variant="solid"
						size="large"
						icon={<Rocket size={18} />}
					>
						Get started
					</ButtonLink>
					<nav className="qs-welcome-links" aria-label="Project links">
						{links.map(link => (
							<a key={link.label} href={link.href} target="_blank" rel="noreferrer">
								{link.label}
							</a>
						))}
					</nav>
				</div>
			</section>
			<div className="qs-flow-grid">
				{flowIds.map(id => {
					const Icon = flows[id].icon;
					return (
						<ButtonLink
							key={id}
							className="qs-flow-card"
							to="/quickstart"
							search={{ flow: id, step: resolveStep(state, id) }}
						>
							<span className="qs-flow-icon">
								<Icon size={20} />
							</span>
							<span className="qs-flow-text">
								<strong>{flows[id].title}</strong>
								<span>{flows[id].description}</span>
							</span>
							<ChevronRight className="qs-chevron" size={18} />
						</ButtonLink>
					);
				})}
			</div>
			<div className="qs-manual">
				<Button
					type="link"
					className="qs-link-button"
					aria-expanded={manual}
					onClick={() => setManual(!manual)}
				>
					Set up manually
				</Button>
				{manual ? props.manualSetup : null}
			</div>
		</div>
	);
}

export function QuickstartHeaderButton() {
	return (
		<ButtonLink to="/quickstart" icon={<Rocket size={16} />}>
			Quickstart
		</ButtonLink>
	);
}
