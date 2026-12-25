import { PlayIcon, PlusIcon, StopIcon } from '@phosphor-icons/react'
import { type FormEvent, useCallback, useEffect, useState } from 'react'
import { type AppStatus, type Task, type TaskPlan, type TaskRun, api } from '../api'
import { Confirm, ErrorText, Field, verbatim } from '../form'
import { useAction, useSettled } from '../hooks'
import {
  EVERY,
  LAST_DAY,
  WEEKDAYS,
  type When,
  fromCron,
  inWords,
  soon,
  toCron,
} from '../schedule'
import { MARKS, ago } from '../status'
import { duration, moment } from '../time'
import './files.css'
import './tasks.css'

const capitalize = (text: string) => text[0]!.toUpperCase() + text.slice(1)

/** Commands that run inside the app, on a schedule. */
export function Tasks({ app }: { app: AppStatus }) {
  const [tasks, setTasks] = useState<Task[] | null>(null)
  const [open, setOpen] = useState<number | null>(null)
  /** The one that is being changed, or a new one. */
  const [editing, setEditing] = useState<Task | 'new' | null>(null)
  const { busy, error, run } = useAction()
  const { name } = app
  const load = useCallback(async () => setTasks(await api.tasks(name)), [name])

  // They run on their own.
  const active = tasks?.some(({ last }) => last?.status === 'active')
  useEffect(() => {
    run(load)
    const timer = setInterval(() => load().catch(() => {}), active ? 1500 : 5000)
    return () => clearInterval(timer)
  }, [run, load, active])

  if (!tasks) return error ? <p className="empty">{error}</p> : <div aria-busy="true" />
  const act = (action: () => Promise<unknown>) =>
    run(async () => {
      await action()
      await load()
    })
  const saved = async () => {
    await load()
    setEditing(null)
  }
  return (
    <div className="settings">
      <ErrorText text={error} />
      {tasks.length > 0 && (
        <ul className="list">
          {tasks.map((task) =>
            editing !== 'new' && editing?.id === task.id ? (
              <li key={task.id} className="deploy">
                <Editor app={app} task={task} onSaved={saved} onCancel={() => setEditing(null)} />
              </li>
            ) : (
              <Item
                key={task.id}
                app={app}
                task={task}
                busy={busy}
                act={act}
                isOpen={open === task.id}
                onToggle={() => setOpen(open === task.id ? null : task.id)}
                onEdit={() => setEditing(task)}
              />
            ),
          )}
        </ul>
      )}
      {editing === 'new' || tasks.length === 0 ? (
        <Editor
          key="new"
          app={app}
          task={null}
          onSaved={saved}
          onCancel={tasks.length > 0 ? () => setEditing(null) : null}
        />
      ) : (
        <div className="row">
          <button className="pill" onClick={() => setEditing('new')}>
            <PlusIcon weight="bold" />
            Add a task
          </button>
        </div>
      )}
    </div>
  )
}

interface ItemProps {
  app: AppStatus
  task: Task
  busy: boolean
  act: (action: () => Promise<unknown>) => void
  isOpen: boolean
  onToggle: () => void
  onEdit: () => void
}

function Item({ app, task, busy, act, isOpen, onToggle, onEdit }: ItemProps) {
  const { id, last } = task
  const isActive = last?.status === 'active'
  const { command, cron, minutes, name, paused } = task
  const pause = () =>
    act(() => api.changeTask(app.name, id, { command, cron, minutes, name, paused: !paused }))
  return (
    <li className="deploy">
      {last && <Mark status={last.status} />}
      <div>
        <strong>{name}</strong>
        <small>
          {inWords(cron)}. {paused ? 'Paused.' : `Next ${soon(task.next_at)}.`}
        </small>
        {last && <small>{aboutRun(last)}</small>}
      </div>
      <div className="row end">
        {isActive ? (
          <button
            className="pill"
            disabled={busy}
            aria-label={`Stop ${name}`}
            onClick={() => act(() => api.cancelTask(app.name, id))}
          >
            <StopIcon weight="fill" />
            Stop
          </button>
        ) : (
          <button
            className="pill"
            disabled={busy || !app.up}
            aria-label={`Run now: ${name}`}
            title={app.up ? undefined : `${app.name} is not running`}
            onClick={() => act(() => api.runTask(app.name, id))}
          >
            <PlayIcon weight="fill" />
            Run now
          </button>
        )}
        <button
          className="pill"
          aria-expanded={isOpen}
          aria-label={`${isOpen ? 'Hide' : 'Details'} of ${name}`}
          onClick={onToggle}
        >
          {isOpen ? 'Hide' : 'Details'}
        </button>
      </div>
      {isOpen && (
        <div className="task-details">
          <pre className="log content" tabIndex={0} aria-label={`Command of ${name}`}>
            {command}
          </pre>
          <div className="row">
            <button className="pill" onClick={onEdit}>
              Edit
            </button>
            <button className="pill" disabled={busy} onClick={pause}>
              {paused ? 'Resume' : 'Pause'}
            </button>
            <Confirm
              label="Delete"
              question={`Delete ${name} and its history?`}
              yes="Yes, delete it"
              disabled={busy}
              onConfirm={() => act(() => api.removeTask(app.name, id))}
            />
          </div>
          <Runs app={app} task={task} />
        </div>
      )}
    </li>
  )
}

function Mark({ status }: { status: TaskRun['status'] }) {
  const kind = status === 'skipped' ? 'canceled' : status
  return (
    <span className={`mark ${kind}`} aria-hidden="true">
      {MARKS[kind]}
    </span>
  )
}

function aboutRun(run: TaskRun): string {
  const { error, finished_at, started_at, times } = run
  const took = duration((finished_at ?? started_at) - started_at)
  switch (run.status) {
    case 'active':
      return `Running since ${moment(started_at)}`
    case 'succeeded':
      return `Worked ${ago(started_at)}, in ${took}`
    case 'failed':
      return `Failed ${ago(started_at)}, after ${took}. ${error}`
    case 'canceled':
      return `Stopped by hand ${ago(started_at)}, after ${took}`
    case 'skipped':
      return times === 1
        ? `Skipped ${moment(started_at)}. ${error}`
        : `Skipped ${times} times, the last ${moment(finished_at ?? started_at)}. ${error}`
  }
}

function Runs({ app, task }: { app: AppStatus; task: Task }) {
  const [runs, setRuns] = useState<TaskRun[] | null>(null)
  const { error, run } = useAction()
  const { last } = task
  // Every change of the last one is a change here.
  const version = `${last?.id} ${last?.status} ${last?.times}`
  useEffect(() => {
    let old = false
    run(async () => {
      const runs = await api.taskRuns(app.name, task.id)
      if (!old) setRuns(runs)
    })
    return () => {
      old = true
    }
  }, [app.name, task.id, version, run])

  if (!runs) return error ? <ErrorText text={error} /> : <div aria-busy="true" />
  if (runs.length === 0) return <small>It did not run yet.</small>
  return (
    <ol className="runs" aria-label={`Last runs of ${task.name}`}>
      {runs.map((run) => (
        <li key={run.id}>
          <strong>
            {capitalize(moment(run.started_at))}
            {!run.scheduled && ', by hand'}
          </strong>
          <small>{aboutRun(run)}</small>
          {run.output && (
            <details open={run === runs[0]}>
              <summary>Output</summary>
              <pre className="log content" tabIndex={0} aria-label="Output">
                {run.output}
              </pre>
            </details>
          )}
        </li>
      ))}
    </ol>
  )
}

const KINDS: Record<When['kind'], string> = {
  minutes: 'Every few minutes',
  hourly: 'Every hour',
  daily: 'Every day',
  weekly: 'Every week',
  monthly: 'Every month',
  cron: 'Cron expression',
}

interface EditorProps {
  app: AppStatus
  task: Task | null
  onSaved: () => Promise<void>
  onCancel: (() => void) | null
}

function Editor({ app, task, onSaved, onCancel }: EditorProps) {
  const { busy, error, run } = useAction()
  const [when, setWhen] = useState<When>(() =>
    task ? fromCron(task.cron) : { kind: 'daily', time: '09:00' },
  )
  const cron = toCron(when)

  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const plan: TaskPlan = {
      name: String(form.get('name')),
      command: String(form.get('command')),
      cron,
      minutes: Number(form.get('minutes')),
      paused: task?.paused ?? false,
    }
    run(async () => {
      await (task ? api.changeTask(app.name, task.id, plan) : api.createTask(app.name, plan))
      await onSaved()
    })
  }
  const choose = (kind: When['kind']) => {
    const time = 'time' in when && when.time ? when.time : '09:00'
    const choices: Record<When['kind'], When> = {
      minutes: { kind: 'minutes', every: 5 },
      hourly: { kind: 'hourly', minute: 0 },
      daily: { kind: 'daily', time },
      weekly: { kind: 'weekly', weekday: 1, time },
      monthly: { kind: 'monthly', day: 1, time },
      // It goes on from what was chosen.
      cron: { kind: 'cron', text: cron },
    }
    setWhen(choices[kind])
  }

  return (
    <form className="card" onSubmit={save}>
      <h2>{task ? `Edit ${task.name}` : 'Run something on a schedule'}</h2>
      {!task && (
        <p>
          A command that runs inside {app.name}, with its files and its environment variables. If it
          fails, you hear about it.
        </p>
      )}
      <div className="fields">
        <Field
          label="Name"
          name="name"
          defaultValue={task?.name}
          placeholder="Clean old files"
          maxLength={60}
          required
        />
        <Field
          label="Command"
          name="command"
          className="code"
          defaultValue={task?.command}
          placeholder="npm run clean"
          maxLength={4000}
          required
          {...verbatim}
        />
      </div>
      <div className="fields thirds task-when">
        <Choice
          label="When"
          value={when.kind}
          onChange={(kind) => choose(kind as When['kind'])}
          options={Object.entries(KINDS)}
        />
        <WhenFields when={when} onChange={setWhen} />
        <Field
          label="Stop it after (minutes)"
          name="minutes"
          type="number"
          min={1}
          max={1440}
          defaultValue={task?.minutes ?? 60}
          required
        />
      </div>
      <Preview cron={cron} />
      <ErrorText text={error} />
      <div className="row">
        <button className="pill dark" disabled={busy}>
          {task ? 'Save' : 'Add task'}
        </button>
        {onCancel && (
          <button type="button" className="pill" onClick={onCancel}>
            Cancel
          </button>
        )}
      </div>
    </form>
  )
}

function WhenFields({ when, onChange }: { when: When; onChange: (when: When) => void }) {
  if (when.kind === 'cron') {
    return (
      <Field
        label="Expression"
        hint="Minute, hour, day, month, and weekday, in UTC."
        className="code"
        value={when.text}
        onChange={(event) => onChange({ ...when, text: event.target.value })}
        required
        {...verbatim}
      />
    )
  }
  if (when.kind === 'minutes') {
    return (
      <Choice
        label="Minutes between runs"
        value={String(when.every)}
        onChange={(every) => onChange({ ...when, every: Number(every) })}
        options={EVERY.map((every) => [String(every), String(every)])}
      />
    )
  }
  if (when.kind === 'hourly') {
    return (
      <Field
        label="Minutes past the hour"
        type="number"
        min={0}
        max={59}
        value={when.minute}
        onChange={(event) =>
          onChange({ ...when, minute: Math.min(59, Math.max(0, event.target.valueAsNumber || 0)) })
        }
        required
      />
    )
  }
  return (
    <>
      {when.kind === 'weekly' && (
        <Choice
          label="On"
          value={String(when.weekday)}
          onChange={(weekday) => onChange({ ...when, weekday: Number(weekday) })}
          options={WEEKDAYS.map((name, number) => [String(number), name])}
        />
      )}
      {when.kind === 'monthly' && (
        <Choice
          label="On day"
          value={String(when.day)}
          onChange={(day) => onChange({ ...when, day: Number(day) })}
          options={Array.from({ length: LAST_DAY }, (_, i) => [String(i + 1), String(i + 1)])}
        />
      )}
      <Field
        label="At"
        type="time"
        value={when.time}
        // While it is being typed it can be empty, which is no time.
        onChange={(event) => event.target.value && onChange({ ...when, time: event.target.value })}
        required
      />
    </>
  )
}

interface ChoiceProps {
  label: string
  value: string
  onChange: (value: string) => void
  options: [value: string, label: string][]
}

function Choice({ label, value, onChange, options }: ChoiceProps) {
  const id = `task-${label.toLowerCase().replaceAll(' ', '-')}`
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <select id={id} value={value} onChange={(event) => onChange(event.target.value)}>
        {options.map(([value, label]) => (
          <option key={value} value={value}>
            {label}
          </option>
        ))}
      </select>
    </div>
  )
}

/** The server knows best when that is, and what is wrong with an expression. */
function Preview({ cron }: { cron: string }) {
  const settled = useSettled(cron, 250)
  const [answer, setAnswer] = useState<{ times: number[] } | { problem: string } | null>(null)
  useEffect(() => {
    let old = false
    api.upcoming(settled).then(
      (times) => old || setAnswer({ times }),
      (err: Error) => old || setAnswer({ problem: err.message }),
    )
    return () => {
      old = true
    }
  }, [settled])
  return (
    <p role="status">
      {answer &&
        ('problem' in answer
          ? answer.problem
          : `Runs ${answer.times.map(soon).join(', then ')}, in the time of this browser.`)}
    </p>
  )
}
