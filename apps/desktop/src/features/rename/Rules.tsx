import { useEffect, useState } from "react"
import { Dialog } from "@base-ui/react/dialog"
import { ArrowDown, ArrowUp, ListFilter, Trash2, X } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import { deleteRule, listRules, parseRule, reorderRules, saveRule, testRule } from "../../lib/ipc"
import type { FileCategory, Proposal, Rule, RuleDraft } from "../../lib/types"
import { Proposals } from "./Proposals"

interface RulesProps {
  folder: string
  onChange: () => void
}

export function Rules({ folder, onChange }: RulesProps) {
  return (
    <Dialog.Root>
      <Dialog.Trigger className="rules-trigger"><ListFilter size={16} /> Rules</Dialog.Trigger>
      <Dialog.Portal>
        <Dialog.Backdrop className="rules-backdrop" />
        <Dialog.Popup className="rules-popup">
          <div className="flex items-center justify-between">
            <Dialog.Title>Organizing rules</Dialog.Title>
            <Dialog.Close aria-label="Close rules" className="button btn-quiet p-2"><X size={18} /></Dialog.Close>
          </div>
          <Dialog.Description>Rules run in order. The first match determines the suggested folder and name.</Dialog.Description>
          <RuleEditor folder={folder} onChange={onChange} />
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  )
}

function RuleEditor({ folder, onChange }: RulesProps) {
  const [rules, setRules] = useState<Rule[]>([])
  const [busy, setBusy] = useState(true)
  const [error, setError] = useState("")
  const [pendingDelete, setPendingDelete] = useState("")
  const [matches, setMatches] = useState<Proposal[]>()
  const [name, setName] = useState("")
  const [extensions, setExtensions] = useState("")
  const [phrase, setPhrase] = useState("")
  const [destination, setDestination] = useState("")
  const [template, setTemplate] = useState("")
  const [autoApply, setAutoApply] = useState(false)
  const [prompt, setPrompt] = useState("")
  const [explanation, setExplanation] = useState("")
  const [category, setCategory] = useState<FileCategory>()
  const [amount, setAmount] = useState("")
  const extIn = extensions.split(",").map(ext => ext.trim().replace(/^\./, "").toLowerCase()).filter(Boolean)
  const draft: RuleDraft = {
    name: name.trim(),
    conditions: { matchMode: "all", extIn, textContainsAny: phrase.trim() ? [phrase.trim()] : [],
      categoryIs: category, amountOver: amount.trim() || undefined },
    action: { targetFolderTemplate: destination.trim(), renameTemplate: template.trim() || null, autoApply },
  }
  const valid = !!(draft.name && destination.trim() && (extIn.length || phrase.trim() || amount.trim() || category))
  async function generate() {
    const { draftRule, explanation } = await parseRule(prompt)
    setMatches(undefined)
    setName(draftRule.name)
    setExtensions(draftRule.conditions.extIn.join(", "))
    setPhrase(draftRule.conditions.textContainsAny[0] ?? "")
    setCategory(draftRule.conditions.categoryIs ?? undefined)
    setAmount(draftRule.conditions.amountOver ?? "")
    setDestination(draftRule.action.targetFolderTemplate)
    setTemplate(draftRule.action.renameTemplate ?? "")
    setAutoApply(false)
    setExplanation(explanation)
  }

  useEffect(() => {
    let active = true
    listRules().then(result => {
      if (active) setRules(result.rules)
    }).catch(err => {
      if (active) setError(errorMessage(err))
    }).finally(() => {
      if (active) setBusy(false)
    })
    return () => { active = false }
  }, [])

  async function run(action: () => Promise<void>) {
    if (busy) return
    setBusy(true)
    setError("")
    setPendingDelete("")
    try {
      await action()
    } catch (err) {
      setError(errorMessage(err))
    } finally {
      setBusy(false)
    }
  }

  function move(index: number, delta: number) {
    const ordered = rules.map(rule => rule.ruleId)
    const [id] = ordered.splice(index, 1)
    if (!id) return
    ordered.splice(index + delta, 0, id)
    void run(async () => {
      setRules((await reorderRules(ordered)).rules)
      onChange()
    })
  }

  async function save() {
    await saveRule(draft)
    onChange()
    setMatches(undefined)
    setName("")
    setExtensions("")
    setPhrase("")
    setDestination("")
    setTemplate("")
    setAutoApply(false)
    setCategory(undefined)
    setAmount("")
    setExplanation("")
    setPrompt("")
    setRules((await listRules()).rules)
  }

  return (
    <fieldset disabled={busy} aria-busy={busy}>
      <ol className="rule-list">
        {rules.map((rule, index) => <li key={rule.ruleId}>
          <div className="grow min-w-0">
            <strong>{rule.name}</strong>{!rule.enabled && " (disabled)"}
            <code>{rule.action.targetFolderTemplate} · {rule.action.autoApply ? "Automatic where allowed" : "Review"}</code>
          </div>
          {pendingDelete === rule.ruleId ? <>
            <Button size="small" onClick={() => setPendingDelete("")}>Cancel</Button>
            <Button size="small" className="negative" onClick={() => void run(async () => {
              await deleteRule(rule.ruleId)
              onChange()
              setRules(rules.filter(current => current.ruleId !== rule.ruleId))
            })}>Confirm delete</Button>
          </> : <>
            <Button size="icon" aria-label={`Move ${rule.name} up`} disabled={!index} onClick={() => move(index, -1)}>
              <ArrowUp size={15} />
            </Button>
            <Button size="icon" aria-label={`Move ${rule.name} down`} disabled={index === rules.length - 1}
              onClick={() => move(index, 1)}><ArrowDown size={15} /></Button>
            <Button size="icon" variant="quiet" aria-label={`Delete ${rule.name}`}
              onClick={() => setPendingDelete(rule.ruleId)}><Trash2 size={15} /></Button>
          </>}
        </li>)}
      </ol>
      <details className="mt-4">
        <summary>Draft from a description</summary>
        <p>Requires Qwen and llama-server. Review the conditions before saving.</p>
        <div className="filters flow">
          <input className="grow" value={prompt} aria-label="Rule description" placeholder="Medical invoices over $100 to Taxes/Medical"
            onChange={e => setPrompt(e.target.value)} />
          <Button disabled={!prompt.trim()} onClick={() => void run(generate)}>Draft rule</Button>
        </div>
        {explanation && <p>{explanation}</p>}
      </details>
      <form className="rule-form" onChange={() => setMatches(undefined)}
        onSubmit={event => {
          event.preventDefault()
          if (folder && valid) void run(async () => setMatches((await testRule(draft, folder)).matches))
        }}>
        <h3 className="eyebrow">New rule</h3>
        <label>Rule name<input placeholder="Travel receipts" value={name} onChange={e => setName(e.target.value)} /></label>
        <label>Extensions<input placeholder="pdf, txt" value={extensions} onChange={e => setExtensions(e.target.value)} /></label>
        <label>Text contains<input placeholder="Booking reference" value={phrase} onChange={e => setPhrase(e.target.value)} /></label>
        <label>Amount over<input placeholder="USD 100" value={amount} onChange={e => setAmount(e.target.value)} /></label>
        {category && <div>Category: {category} <Button size="small" onClick={() => { setCategory(undefined); setMatches(undefined) }}>Remove condition</Button></div>}
        <p>Files must meet every condition you enter. Amounts match the specified currency only.</p>
        <label>Target subfolder<input placeholder="Travel/Receipts" value={destination}
          onChange={e => setDestination(e.target.value)} /></label>
        <label>Name template (optional)<input placeholder="{date}_{vendor}.{ext}" value={template}
          onChange={e => setTemplate(e.target.value)} /></label>
        <div><label className="recursive"><input type="checkbox" checked={autoApply} onChange={e => setAutoApply(e.target.checked)} />
          Apply automatically in folders that allow it</label></div>
        <p>{folder ? <>Test top-level files in <bdi>{folder}</bdi></> : "Choose a folder in Smart Rename to test this rule."}</p>
        <div className="flex gap-3">
          <Button type="submit" disabled={!valid || !folder}>Test rule</Button>
          <Button variant="solid" disabled={!valid} onClick={() => void run(save)}>Save rule</Button>
        </div>
      </form>
      {busy && <p role="status">Checking rules…</p>}
      {error && <ErrorMessage error={error} />}
      {matches && (matches.length
        ? <Proposals folder={folder} proposals={matches} />
        : <p role="status">No files matched this rule.</p>)}
    </fieldset>
  )
}
