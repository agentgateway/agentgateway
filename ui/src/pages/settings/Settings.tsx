import { Link, Outlet, useRouterState } from '@tanstack/react-router';
import { Menu } from 'antd';

import { tr } from '@/i18n';

export const settingsTabs = [
	{ to: '/settings/ui', label: () => tr('nav.ui') },
	{ to: '/settings/observability', label: () => tr('nav.observability') }
] as const;

export function SettingsLayout() {
	const pathname = useRouterState({ select: state => state.location.pathname });
	const active = settingsTabs.find(tab => pathname.endsWith(tab.to));
	const settingsLabel = tr('nav.settings');
	return (
		<div className="settings-layout">
			<nav className="settings-nav nav-list" aria-label={settingsLabel}>
				<Menu
					mode="inline"
					inlineIndent={9}
					selectedKeys={active ? [active.to] : []}
					items={[
						{
							type: 'group',
							key: 'settings',
							label: settingsLabel,
							children: settingsTabs.map(tab => ({
								key: tab.to,
								label: <Link to={tab.to}>{tab.label()}</Link>
							}))
						}
					]}
				/>
			</nav>
			<div className="settings-content">
				<Outlet />
			</div>
		</div>
	);
}
