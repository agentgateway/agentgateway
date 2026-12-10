import { Link, Outlet, useNavigate, useRouterState } from '@tanstack/react-router';
import { Breadcrumb, Button, Dropdown, Layout, Menu, type MenuProps, Select } from 'antd';
import {
	BarChart3,
	Bolt,
	Bot,
	Boxes,
	Braces,
	Cable,
	ChevronDown,
	ChevronRight,
	Coins,
	FileCode2,
	GitFork,
	Globe,
	Home,
	KeyRound,
	Languages,
	LogOut,
	Menu as MenuIcon,
	MessageSquarePlus,
	Moon,
	Network,
	Play,
	Route,
	ScrollText,
	Server,
	Shield,
	ShieldCheck,
	SlidersHorizontal,
	Sun,
	UserRound
} from 'lucide-react';
import { useRef, useState } from 'react';

import { apiBase } from '@/api/base';
import type { RuntimeUser } from '@/api/runtimeApi';
import logoDark from '@/assets/agw-dark.svg';
import logoLight from '@/assets/agw-light.svg';
import { StatusBanner, Tooltip, useDismissiblePopover } from '@/components/Primitives';
import { useConfigDumpMode, useRuntimeInfo } from '@/hooks';
import { type AppLanguage, setLanguage, tr, useAppLanguage } from '@/i18n';
import { useTheme } from '@/theme';

type NavItemConfig = {
	to: string;
	label: string;
	icon: React.ComponentType<{ size?: number }>;
	placeholder?: boolean;
	groupStart?: boolean;
	exact?: boolean;
};

function getProjectLinks() {
	return [
		{
			label: 'GitHub',
			href: 'https://github.com/agentgateway/agentgateway',
			icon: GitFork
		},
		{
			label: tr('shell.documentation'),
			href: 'https://agentgateway.dev/docs/standalone/latest/',
			icon: Globe
		},
		{
			label: tr('shell.feedback'),
			href: 'https://github.com/agentgateway/agentgateway/issues/new?title=UI%20feedback%3A%20&body=Thanks%20for%20trying%20the%20agentgateway%20UI.%0A%0AWhat%20happened%3F%0A%0AWhat%20did%20you%20expect%20instead%3F%0A%0AAny%20screenshots%2C%20logs%2C%20or%20config%20that%20would%20help%3F',
			icon: MessageSquarePlus
		}
	] as const;
}

export function Shell() {
	const router = useRouterState();
	const navigate = useNavigate();
	const runtime = useRuntimeInfo();
	const mode = useConfigDumpMode();
	const dumpMode = mode.data?.mode === 'dump';
	const sections = runtime.data?.config;
	const { theme, toggleTheme } = useTheme();
	const language = useAppLanguage();
	const projectLinks = getProjectLinks();
	const navGroups = navigationGroups({
		hasLlm: !dumpMode && (sections?.llm ?? true),
		hasMcp: !dumpMode && (sections?.mcp ?? true),
		hasTraffic: dumpMode || (sections?.traffic ?? true),
		hasBinds: dumpMode || (sections?.binds ?? false),
		dumpMode
	});
	const nav = navGroups.flatMap(group => group.items);
	const matchedNav = nav
		.filter(item => navItemActive(item, router.location.pathname))
		.sort((left, right) => right.to.length - left.to.length)[0];
	const currentNav = matchedNav ?? nav[0];
	const currentGroup = navGroups.find(group => group.items.includes(currentNav));
	const CurrentIcon = currentNav.icon;
	const selectedKeys = matchedNav && !matchedNav.placeholder ? [matchedNav.to] : [];
	const menuItems: MenuProps['items'] = navGroups.map(group => ({
		type: 'group',
		key: group.title,
		label: group.title,
		children: group.items.map(item => {
			const Icon = item.icon;
			return {
				key: item.to,
				icon: <Icon size={17} />,
				label: <Link to={item.to}>{item.label}</Link>,
				className: item.groupStart ? 'nav-group-start' : undefined
			};
		})
	}));
	// Keyboard Enter lands on the item, not its Link; a clicked Link has already navigated.
	const onNavClick: MenuProps['onClick'] = ({ key, domEvent }) => {
		if (!(domEvent.target as Element).closest('a')) navigate({ to: key });
	};

	return (
		<Layout className="app-shell" hasSider>
			<Layout.Sider className="sidebar" width={220}>
				<Link to="/" className="brand" aria-label={tr('shell.brandHome')}>
					<img className="brand-logo brand-logo-light" src={logoLight} alt="agentgateway" />
					<img className="brand-logo brand-logo-dark" src={logoDark} alt="agentgateway" />
					{runtime.data?.build.version && (
						<small title={runtime.data.build.gitRevision}>{runtime.data.build.version}</small>
					)}
				</Link>
				<nav className="nav-list" aria-label={tr('shell.primaryNavigation')}>
					<Menu
						mode="inline"
						inlineIndent={9}
						items={menuItems}
						selectedKeys={selectedKeys}
						onClick={onNavClick}
					/>
				</nav>
				<div className="sidebar-links">
					{projectLinks.map(link => {
						const Icon = link.icon;
						return (
							<Tooltip content={link.label} key={link.href} side="top">
								<Button
									type="text"
									href={link.href}
									target="_blank"
									rel="noreferrer"
									aria-label={link.label}
									icon={<Icon size={17} />}
								/>
							</Tooltip>
						);
					})}
				</div>
			</Layout.Sider>
			<Layout className="main-area">
				<Layout.Header className="topbar">
					<div className="topbar-left">
						<div className="mobile-nav">
							<Dropdown
								transitionName=""
								trigger={['click']}
								menu={{ items: menuItems, selectedKeys, onClick: onNavClick }}
								classNames={{ root: 'mobile-nav-menu' }}
							>
								<Button className="mobile-nav-trigger" icon={<MenuIcon size={17} />}>
									<CurrentIcon size={16} />
									<span>{currentNav.label}</span>
								</Button>
							</Dropdown>
						</div>
						{matchedNav && currentGroup && (
							<Breadcrumb
								className="breadcrumb"
								aria-label={tr('shell.breadcrumb')}
								separator={<ChevronRight size={14} />}
								items={[{ title: currentGroup.title }, { title: matchedNav.label }]}
							/>
						)}
					</div>
					<div className="topbar-controls">
						{runtime.data?.user && <UserMenu user={runtime.data.user} />}
						<Select<AppLanguage>
							className="language-switcher"
							aria-label={tr('language.select')}
							value={language}
							prefix={<Languages size={15} aria-hidden="true" />}
							popupMatchSelectWidth={false}
							options={[
								{ value: 'en', label: tr('language.english') },
								{ value: 'zh-CN', label: tr('language.simplifiedChinese') }
							]}
							onChange={next => {
								void setLanguage(next);
							}}
						/>
						<Tooltip content={tr('shell.toggleTheme')}>
							<Button
								aria-label={tr('shell.toggleTheme')}
								onClick={toggleTheme}
								icon={theme === 'dark' ? <Sun size={18} /> : <Moon size={18} />}
							/>
						</Tooltip>
					</div>
				</Layout.Header>
				<Layout.Content className="content">
					{runtime.data?.configReload && !runtime.data.configReload.synchronized && (
						<StatusBanner state="warn" title={tr('shell.configReloadFailed')}>
							{tr('shell.configReloadFailedBody')}
						</StatusBanner>
					)}
					{runtime.data?.ui.configStoreMode === 'readOnly' && (
						<StatusBanner state="info" title={tr('shell.readOnlyMode')}>
							{tr('shell.readOnlyModeBody')}
						</StatusBanner>
					)}
					<Outlet />
				</Layout.Content>
			</Layout>
		</Layout>
	);
}

function UserMenu({ user }: { user: RuntimeUser }) {
	const [open, setOpen] = useState(false);
	const trigger = useRef<HTMLButtonElement>(null);
	const ref = useDismissiblePopover<HTMLDivElement>(open, () => {
		setOpen(false);
		trigger.current?.focus();
	});
	const label = user.name || user.email || user.subject || tr('shell.signedIn');
	const initials = user.name
		? user.name
				.split(/\s+/)
				.slice(0, 2)
				.map(part => Array.from(part)[0])
				.join('')
				.toLocaleUpperCase()
		: Array.from(user.email || user.subject || '')
				.slice(0, 1)
				.join('')
				.toLocaleUpperCase();

	return (
		<div className="user-menu" ref={ref}>
			<Button
				ref={trigger}
				type="text"
				className="user-menu-trigger"
				aria-label={tr('shell.accountLabel', { label })}
				aria-expanded={open}
				aria-controls="user-menu-panel"
				onClick={() => setOpen(!open)}
			>
				<span className="user-avatar" aria-hidden="true">
					{initials || <UserRound size={16} />}
				</span>
				<span className="user-menu-name">{label}</span>
				<ChevronDown size={14} aria-hidden="true" />
			</Button>
			{open && (
				<section
					id="user-menu-panel"
					className="user-menu-panel"
					aria-label={tr('shell.accountMenu')}
				>
					<div className="user-menu-identity">
						<span className="user-menu-caption">{tr('shell.signedInAs')}</span>
						<strong>{label}</strong>
						{user.email && user.email !== label && <span>{user.email}</span>}
					</div>
					{user.canLogout && (
						<form action={`${apiBase}/api/auth/logout`} method="post">
							<Button type="text" block htmlType="submit" icon={<LogOut size={16} />}>
								{tr('shell.signOut')}
							</Button>
						</form>
					)}
				</section>
			)}
		</div>
	);
}

function navigationGroups(options: {
	hasBinds: boolean;
	hasLlm: boolean;
	hasMcp: boolean;
	hasTraffic: boolean;
	dumpMode: boolean;
}): ReadonlyArray<{ title: string; items: readonly NavItemConfig[] }> {
	const groups: Array<{ title: string; items: readonly NavItemConfig[] }> = [
		{
			title: tr('nav.gateway'),
			items: [{ to: '/', label: tr('nav.home'), icon: Home }]
		}
	];
	if (!options.dumpMode) {
		groups.push({
			title: tr('nav.llm'),
			items: options.hasLlm
				? [
						{ to: '/llm/models', label: tr('nav.models'), icon: Bot },
						{ to: '/llm/providers', label: tr('nav.providers'), icon: Boxes },

						{
							to: '/llm/policies',
							label: tr('nav.policies'),
							icon: Bolt,
							groupStart: true
						},
						{ to: '/llm/guardrails', label: tr('nav.guardrails'), icon: Shield },
						{ to: '/llm/keys', label: tr('nav.keys'), icon: KeyRound },
						{ to: '/llm/costs', label: tr('nav.costs'), icon: Coins },

						{
							to: '/llm/analytics',
							label: tr('nav.analytics'),
							icon: BarChart3,
							groupStart: true
						},
						{ to: '/llm/logs', label: tr('nav.logs'), icon: ScrollText },

						{
							to: '/llm/client-setup',
							label: tr('nav.clientSetup'),
							icon: Cable,
							groupStart: true
						},
						{ to: '/llm/playground', label: tr('nav.chatPlayground'), icon: Play }
					]
				: [
						{
							to: '/llm/get-started',
							label: tr('nav.getStarted'),
							icon: Bot,
							placeholder: true
						}
					]
		});
		groups.push({
			title: tr('nav.mcp'),
			items: options.hasMcp
				? [
						{ to: '/mcp/servers', label: tr('nav.servers'), icon: Server },
						{ to: '/mcp/policies', label: tr('nav.policies'), icon: ShieldCheck },
						{ to: '/mcp/playground', label: tr('nav.toolPlayground'), icon: Play }
					]
				: [
						{
							to: '/mcp/get-started',
							label: tr('nav.getStarted'),
							icon: Server,
							placeholder: true
						}
					]
		});
	} else {
		groups.push({
			title: tr('nav.llm'),
			items: [
				{ to: '/llm/models', label: tr('nav.models'), icon: Bot },
				{ to: '/llm/client-setup', label: tr('nav.clientSetup'), icon: Cable }
			]
		});
	}
	groups.push({
		title: tr('nav.traffic'),
		items: options.dumpMode
			? [
					{ to: '/traffic/listeners', label: tr('nav.listeners'), icon: Network },
					{ to: '/traffic/routes', label: tr('nav.routes'), icon: Route },
					{ to: '/traffic/policies', label: tr('nav.policies'), icon: ShieldCheck }
				]
			: options.hasTraffic
				? [
						{ to: '/traffic/gateways', label: tr('nav.gateways'), icon: Network },
						...(options.hasBinds
							? [
									{
										to: '/traffic/listeners',
										label: tr('nav.listeners'),
										icon: Network
									}
								]
							: []),
						{ to: '/traffic/routes', label: tr('nav.routes'), icon: Route }
					]
				: [
						{
							to: '/traffic/get-started',
							label: tr('nav.getStarted'),
							icon: Network,
							placeholder: true
						}
					]
	});
	groups.push({
		title: tr('nav.tools'),
		items: options.dumpMode
			? [{ to: '/cel', label: tr('nav.celPlayground'), icon: Braces }]
			: [
					{ to: '/cel', label: tr('nav.celPlayground'), icon: Braces },
					{
						to: '/raw-config',
						label: tr('nav.rawConfiguration'),
						icon: FileCode2,
						exact: true
					},
					{
						to: '/settings',
						label: tr('nav.settings'),
						icon: SlidersHorizontal
					}
				]
	});
	return groups;
}

function navItemActive(item: { to: string; exact?: boolean }, path: string) {
	if (item.to === '/') return path === '/';
	if (item.exact) return path === item.to;
	return path === item.to || path.startsWith(`${item.to}/`);
}
