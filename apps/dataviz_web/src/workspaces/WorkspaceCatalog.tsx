import React, { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import { connectionCopy } from '../connections/copy';
import { refused } from '../connections/importRun';
import { useStagedUpload } from '../connections/stagedUpload';
import { UPLOAD_EXTENSIONS, UploadApi, createWorkspaceUploadApi, fileProblem } from '../connections/upload';
import type { UploadedSource } from '../connections/upload';
import { rejectsFile, uploadError } from '../connections/uploadError';
import { AccessPanel, accessTargetKey } from './AccessPanel';
import type { CatalogProject, MemberTarget, Workspace, WorkspaceApi } from './api';
import { errorMessage, formatDate, roleName, workspaceCopy } from './copy';
import type { WorkspaceLocale } from './copy';
import { WorkspaceCatalogSkeletonContent, WorkspaceTableSkeleton } from '../skeleton/WorkspaceSkeletons';
import './workspaces.css';

interface ProjectLinks {
  editorHref: (project: CatalogProject) => string;
  viewerHref: (project: CatalogProject) => string | null;
}

export interface WorkspaceUploadsConfig {
  apiBaseUrl: string;
  fetchImpl: typeof fetch;
}

const defaultProjectLinks: ProjectLinks = {
  editorHref: (project) => `?mode=author&project=${encodeURIComponent(project.id)}`,
  viewerHref: (project) => project.published ? `?mode=viewer&version=${encodeURIComponent(project.published.version_id)}` : null,
};

interface WorkspaceCatalogProps {
  api: WorkspaceApi;
  locale: WorkspaceLocale;
  links?: ProjectLinks;
  uploads?: WorkspaceUploadsConfig;
  converter?: (panel: { workspaceId: string; onCreated: (project: CatalogProject) => void; onClose: () => void }) => React.ReactNode;
}

type Load = { status: 'loading' } | { status: 'error'; error: unknown } | { status: 'empty' } | { status: 'ready'; workspace: Workspace };
type Panel = { target: MemberTarget; title: string } | null;

function newKey(): string {
  return typeof crypto !== 'undefined' && 'randomUUID' in crypto ? crypto.randomUUID() : `k-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

const STEM = /\.[^.]+$/;
const suggestName = (file: string) => file.replace(STEM, '').trim().slice(0, 100).trim();

function CreateProjectForm({ api, workspaceId, locale, uploads, onCreated, onCancel }: {
  api: WorkspaceApi; workspaceId: string; locale: WorkspaceLocale;
  uploads?: WorkspaceUploadsConfig;
  onCreated: (project: CatalogProject) => void; onCancel: () => void;
}) {
  const t = workspaceCopy[locale];
  const uploadCopy = useMemo(() => connectionCopy(locale).upload, [locale]);
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [file, setFile] = useState<File | null>(null);
  const [pending, setPending] = useState(false);
  const [waitingUpload, setWaitingUpload] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const key = useRef(newKey());
  const jobKey = useRef(newKey());
  const createdProject = useRef<CatalogProject | null>(null);
  const active = useRef<AbortController | null>(null);
  const nameId = useId();
  const descriptionId = useId();
  const fileId = useId();
  const nameInput = useRef<HTMLInputElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const wsUpload = useMemo(
    () => uploads ? createWorkspaceUploadApi(uploads.fetchImpl, uploads.apiBaseUrl, workspaceId) : null,
    [uploads, workspaceId],
  );
  const { staged, state: uploadState } = useStagedUpload<UploadedSource>(
    (next, signal) => wsUpload ? wsUpload.upload(next, signal) : Promise.reject(new Error('Uploads unavailable')),
    (uploaded) => wsUpload?.deleteUpload(uploaded.source_key),
    wsUpload,
  );
  useEffect(() => { nameInput.current?.focus(); return () => active.current?.abort(); }, []);
  const handledError = useRef<unknown>(null);
  useEffect(() => {
    if (pending || uploadState.status !== 'failed' || !uploadState.error || handledError.current === uploadState.error) { return; }
    handledError.current = uploadState.error;
    const { code } = uploadError(uploadState.error);
    if (code === 'CANCELLED' || (uploadState.error instanceof DOMException && uploadState.error.name === 'AbortError')) { return; }
    setFormError(uploadCopy.errors[code] ?? uploadCopy.unknown);
    if (rejectsFile(code)) {
      staged.discard();
      setFile(null);
      if (fileInput.current) { fileInput.current.value = ''; }
    }
  }, [pending, uploadState, uploadCopy, staged]);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!name.trim() || pending) { return; }
    const controller = new AbortController();
    active.current = controller;
    setPending(true);
    setFormError(null);
    let firstSubmission = false;
    try {
      let source: UploadedSource | null = null;
      if (file && uploads) {
        if (staged.snapshot().status !== 'ready') { setWaitingUpload(true); }
        source = await staged.wait(controller.signal);
        setWaitingUpload(false);
        if (controller.signal.aborted) { return; }
      }
      let project = createdProject.current;
      if (!project) {
        const result = await api.createProject(workspaceId, { description, name: name.trim() }, key.current);
        project = result.project;
        createdProject.current = project;
      }
      if (source && uploads) {
        const projectUpload = new UploadApi(uploads.fetchImpl, uploads.apiBaseUrl, project.id);
        const versionId = project.draft?.version_id ?? await projectUpload.currentVersion(controller.signal);
        firstSubmission = staged.hasPending();
        staged.attach();
        await projectUpload.start(source, versionId, jobKey.current, controller.signal);
      }
      key.current = newKey();
      jobKey.current = newKey();
      createdProject.current = null;
      setPending(false);
      onCreated(project);
    } catch (error) {
      if (controller.signal.aborted) { return; }
      setWaitingUpload(false);
      const { code, status } = uploadError(error);
      if (firstSubmission && refused(status)) { staged.detach(); }
      if (file && rejectsFile(code)) {
        staged.discard();
        setFile(null);
        if (fileInput.current) { fileInput.current.value = ''; }
      }
      setFormError(Object.hasOwn(uploadCopy.errors, code) ? uploadCopy.errors[code] : errorMessage(t, error));
      setPending(false);
    }
  };
  const edit = (setter: (value: string) => void) => (event: React.ChangeEvent<HTMLInputElement>) => {
    key.current = newKey();
    setter(event.target.value);
  };
  return <form className="dv-ws-form" onSubmit={submit} aria-label={t.newProject}>
    <div className="dv-ws-fields">
      <div><label htmlFor={nameId}>{t.name}</label>
        <input id={nameId} ref={nameInput} required maxLength={100} disabled={pending || Boolean(createdProject.current)} value={name} onChange={edit(setName)} /></div>
      <div><label htmlFor={descriptionId}>{t.description}</label>
        <input id={descriptionId} maxLength={500} disabled={pending || Boolean(createdProject.current)} value={description} onChange={edit(setDescription)} /></div>
      {uploads && <div><label htmlFor={fileId}>{t.file}</label>
        <input id={fileId} ref={fileInput} type="file" accept={UPLOAD_EXTENSIONS.join(',')} disabled={pending} onChange={(event) => {
          const next = event.target.files?.[0];
          setFormError(null);
          jobKey.current = newKey();
          if (!next) { staged.discard(); setFile(null); return; }
          const code = fileProblem(next);
          if (code) {
            staged.discard();
            setFile(null);
            if (fileInput.current) { fileInput.current.value = ''; }
            setFormError(uploadCopy.errors[code] ?? uploadCopy.unknown);
            return;
          }
          setFile(next);
          setName((current) => current.trim() ? current : suggestName(next.name));
          staged.pick(next);
        }} />
        {!pending && file && uploadState.status === 'uploading' && <p role="status">{t.uploadingFile}</p>}
        {!pending && file && uploadState.status === 'ready' && <p role="status">{t.fileReady}</p>}
      </div>}
    </div>
    {formError && <p role="alert" className="dv-ws-error">{formError}</p>}
    <div className="dv-ws-row">
      <button type="submit" className="dv-ws-primary" disabled={pending || !name.trim()}>{pending ? (waitingUpload ? t.waitingUpload : t.creating) : t.create}</button>
      <button type="button" onClick={() => { staged.discard(); onCancel(); }} disabled={pending}>{t.cancel}</button>
    </div>
  </form>;
}

export function WorkspaceCatalog({ api, locale, links = defaultProjectLinks, uploads, converter }: WorkspaceCatalogProps) {
  const t = workspaceCopy[locale];
  const [load, setLoad] = useState<Load>({ status: 'loading' });
  const [projects, setProjects] = useState<CatalogProject[]>([]);
  const [cursor, setCursor] = useState<string | null>(null);
  const [projectsState, setProjectsState] = useState<{ status: 'loading' | 'ready' } | { status: 'error'; error: unknown }>({ status: 'loading' });
  const [moreError, setMoreError] = useState<{ error: unknown } | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const [creating, setCreating] = useState(false);
  const [converting, setConverting] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [panel, setPanel] = useState<Panel>(null);
  const controller = useRef<AbortController | null>(null);

  const start = useCallback(async () => {
    controller.current?.abort();
    const current = new AbortController();
    controller.current = current;
    setLoad({ status: 'loading' });
    setProjectsState({ status: 'loading' });
    setLoadingMore(false);
    setMoreError(null);
    try {
      const [workspace] = await api.listWorkspaces(current.signal);
      if (current.signal.aborted) { return; }
      if (!workspace) { setLoad({ status: 'empty' }); return; }
      setLoad({ status: 'ready', workspace });
      const page = await api.listProjects(workspace.id, null, current.signal);
      if (current.signal.aborted) { return; }
      setProjects(page.items);
      setCursor(page.next_cursor);
      setProjectsState({ status: 'ready' });
    } catch (error) {
      if (current.signal.aborted) { return; }
      const failed = { error, status: 'error' as const };
      setLoad((previous) => previous.status === 'ready' ? previous : failed);
      setProjectsState(failed);
    }
  }, [api]);

  useEffect(() => { start(); return () => controller.current?.abort(); }, [start]);

  if (load.status === 'loading') {
    return (
      <section aria-busy="true" className="dv-ws" data-skeleton="workspace-catalog">
        <WorkspaceCatalogSkeletonContent label={t.loading} locale={locale} />
      </section>
    );
  }
  if (load.status === 'error') {
    return <section className="dv-ws"><div role="alert" className="dv-ws-error"><p>{errorMessage(t, load.error)}</p><button type="button" onClick={start}>{t.retry}</button></div></section>;
  }
  if (load.status === 'empty') { return <section className="dv-ws"><p>{t.noWorkspace}</p></section>; }

  const { workspace } = load;
  const showDraft = projects.some((project) => project.capabilities.edit);
  const more = async () => {
    const current = controller.current;
    if (!current || current.signal.aborted) { return; }
    const stale = () => controller.current !== current || current.signal.aborted;
    setLoadingMore(true);
    setMoreError(null);
    try {
      const page = await api.listProjects(workspace.id, cursor, current.signal);
      if (stale()) { return; }
      setProjects((items) => {
        const known = new Set(items.map((item) => item.id));
        const fresh = page.items.filter((item) => {
          if (known.has(item.id)) { return false; }
          known.add(item.id);
          return true;
        });
        return [...items, ...fresh];
      });
      setCursor(page.next_cursor);
    } catch (error) {
      if (stale()) { return; }
      setMoreError({ error });
    }
    setLoadingMore(false);
  };

  const addProject = (project: CatalogProject) => setProjects((items) => [project, ...items.filter((item) => item.id !== project.id)]);

  return <section className="dv-ws" aria-labelledby="dv-ws-title">
    <header className="dv-ws-row dv-ws-between">
      <h1 id="dv-ws-title">{workspace.name}</h1>
      <div className="dv-ws-row">
        {workspace.can_create_project && !creating && <button type="button" className="dv-ws-primary" onClick={() => { setCreating(true); setNotice(null); }}>{t.newProject}</button>}
        {workspace.can_create_project && converter && <button type="button" aria-haspopup="dialog" aria-expanded={converting} onClick={(event) => { event.currentTarget.focus(); setConverting(true); }}>{t.convertTableau}</button>}
        {workspace.capabilities.manage && <button type="button" aria-haspopup="dialog" aria-expanded={!!panel && !panel.target.projectId} onClick={(event) => { event.currentTarget.focus(); setPanel({ target: { workspaceId: workspace.id }, title: t.workspaceAccess }); }}>{t.members}</button>}
      </div>
    </header>
    {creating && <CreateProjectForm api={api} workspaceId={workspace.id} locale={locale} uploads={uploads} onCancel={() => setCreating(false)}
      onCreated={(project) => {
        setCreating(false);
        addProject(project);
        setNotice(t.created(project.name));
      }} />}
    {converting && converter?.({ onClose: () => setConverting(false), onCreated: addProject, workspaceId: workspace.id })}
    {notice && <p role="status">{notice}</p>}
    {panel && <AccessPanel api={api} key={accessTargetKey(panel.target)} locale={locale} target={panel.target} title={panel.title} onClose={() => setPanel(null)} />}

    <h2 className="dv-ws-visually-hidden">{t.projects}</h2>
    {projectsState.status === 'loading' && (
      <WorkspaceTableSkeleton
        columns={workspace.capabilities.edit
          ? [t.project, t.published, t.draft, t.access, t.actions]
          : [t.project, t.published, t.access, t.actions]}
        label={t.loadingProjects}
        rows={4}
      />
    )}
    {projectsState.status === 'error' && <div role="alert" className="dv-ws-error"><p>{errorMessage(t, projectsState.error)}</p><button type="button" onClick={start}>{t.retry}</button></div>}
    {projectsState.status === 'ready' && projects.length === 0 && !cursor && <p>{workspace.can_create_project ? t.noProjects : t.noProjectsViewer}</p>}
    {projectsState.status === 'ready' && projects.length > 0 && <div className="dv-ws-table">
      <table>
        <thead><tr>
          <th scope="col">{t.project}</th><th scope="col">{t.published}</th>
          {showDraft && <th scope="col">{t.draft}</th>}
          <th scope="col">{t.access}</th><th scope="col">{t.actions}</th>
        </tr></thead>
        <tbody>{projects.map((project) => {
          const viewer = links.viewerHref(project);
          return <tr key={project.id}>
            <th scope="row"><span className="dv-ws-name">{project.name}</span>{project.description && <div className="dv-ws-muted">{project.description}</div>}</th>
            <td data-label={t.published}>{project.published
              ? <>{t.version(project.published.version_number)} <time className="dv-ws-muted" dateTime={project.published.published_at ?? undefined}>{formatDate(locale, project.published.published_at)}</time></>
              : <span className="dv-ws-muted">{t.notPublished}</span>}</td>
            {showDraft && <td data-label={t.draft}>{project.draft
              ? <>{t.version(project.draft.version_number)} <span className="dv-ws-muted">{project.draft.has_unpublished_changes ? t.unpublishedChanges : t.matchesPublished}</span></>
              : null}</td>}
            <td data-label={t.access}>{roleName(t, project.role)}</td>
            <td className="dv-ws-actions">
              {project.capabilities.edit && <a href={links.editorHref(project)} aria-label={`${t.openEditor}: ${project.name}`}>{t.openEditor}</a>}
              {viewer && <a href={viewer} aria-label={`${t.openViewer}: ${project.name}`}>{t.openViewer}</a>}
              {project.capabilities.manage && <button type="button" aria-label={`${t.share}: ${project.name}`} aria-haspopup="dialog" aria-expanded={panel?.target.projectId === project.id}
                onClick={(event) => { event.currentTarget.focus(); setPanel({ target: { projectId: project.id, workspaceId: workspace.id }, title: t.projectAccess(project.name) }); }}>{t.share}</button>}
            </td>
          </tr>;
        })}</tbody>
      </table>
    </div>}
    {cursor && projectsState.status === 'ready' && <button type="button" disabled={loadingMore} onClick={more}>{t.loadMore}</button>}
    {moreError && <p role="alert" className="dv-ws-error">{errorMessage(t, moreError.error)}</p>}
  </section>;
}
