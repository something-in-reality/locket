import Locket.Spec

/-!
# The systems of a host

A host does not trust the log: it checks the signature and the number of each configuration that it receives.
-/

namespace Locket

/-- A system and the number of the configuration that contains it. -/
structure System where
  (number : Nat) (path : String)
deriving DecidableEq

/-- A host with its last configuration, the systems that the boot loader has received, and the systems that have run since. -/
structure Host where
  configuration : Configuration := ⟨0, [], []⟩
  installed : List System := []
  started : List System := []
deriving DecidableEq

inductive Host.Action
  /-- The host receives a value as a configuration, from the log or from anybody else. -/
  | receive (configuration : Configuration)
  /-- The host performs the step `Boot` for the system of its configuration. -/
  | install
  /-- The host switches to the last installed system, or boots any of them: if one does not start, the boot loader selects another. -/
  | start (index : Nat)

/-- `signed` holds of the configurations that a holder of the locket's key has signed. -/
def Host.act (signed : Configuration → Bool) (name : String) (host : Host) : Host.Action → Host
  | .receive c => if signed c ∧ host.configuration.number < c.number then { host with configuration := c } else host
  | .install => match host.configuration.systems.lookup name with
    | some path => { host with installed := host.installed ++ [⟨host.configuration.number, path⟩] }
    | none => host
  | .start index => match host.installed[index]? with
    | some system => { host with started := host.started ++ [system] }
    | none => host

/-- A host after its actions, whatever it receives and in any order. -/
def Host.after (signed : Configuration → Bool) (name : String) (actions : List Host.Action) : Host :=
  actions.foldl (Host.act signed name) {}

variable {signed : Configuration → Bool} {name : String} {actions : List Host.Action}

/-- What holds of a host after every action. -/
def Host.Invariant (signed : Configuration → Bool) (name : String) (host : Host) : Prop :=
  (host.configuration = ⟨0, [], []⟩ ∨ signed host.configuration) ∧
  (∀ system ∈ host.installed, system.number ≤ host.configuration.number ∧
    (system.number = host.configuration.number → host.configuration.systems.lookup name = some system.path) ∧
    ∃ c, signed c ∧ c.number = system.number ∧ c.systems.lookup name = some system.path) ∧
  host.installed.Pairwise (fun a b => a.number ≤ b.number ∧ (a.number = b.number → a = b)) ∧
  ∀ system ∈ host.started, system ∈ host.installed

theorem host_invariant : (Host.after signed name actions).Invariant signed name := by
  suffices h : ∀ host : Host, host.Invariant signed name → (actions.foldl (Host.act signed name) host).Invariant signed name from
    h {} ⟨.inl rfl, by simp, .nil, by simp⟩
  induction actions with
  | nil => exact fun _ h => h
  | cons action actions ih =>
    intro host ⟨h₁, h₂, h₃, h₄⟩
    refine ih _ ?_
    cases action with
    | receive c =>
      simp only [Host.act]
      split
      · rename_i h
        refine ⟨.inr h.1, fun system member => ?_, h₃, h₄⟩
        have ⟨less, _, signed⟩ := h₂ system member
        exact ⟨by simp; omega, by simp; omega, signed⟩
      · exact ⟨h₁, h₂, h₃, h₄⟩
    | install =>
      simp only [Host.act]
      split
      · rename_i path h
        have signed : signed host.configuration := h₁.resolve_left fun none => by simp [none] at h
        refine ⟨h₁, ?_, ?_, fun system member => List.mem_append_left _ (h₄ system member)⟩
        · intro system member
          rcases List.mem_append.1 member with member | member
          · exact h₂ system member
          · cases List.mem_singleton.1 member
            exact ⟨Nat.le_refl _, fun _ => h, _, signed, rfl, h⟩
        · refine List.pairwise_append.2 ⟨h₃, List.pairwise_singleton .., fun a member b last => ?_⟩
          cases List.mem_singleton.1 last
          have ⟨less, same, _⟩ := h₂ a member
          refine ⟨less, fun equal => ?_⟩
          have := (same equal).symm.trans h
          cases a; simp_all
      · exact ⟨h₁, h₂, h₃, h₄⟩
    | start index =>
      simp only [Host.act]
      split
      · rename_i system h
        refine ⟨h₁, h₂, h₃, fun other member => ?_⟩
        rcases List.mem_append.1 member with member | member
        · exact h₄ other member
        · cases List.mem_singleton.1 member; exact List.mem_of_getElem? h
      · exact ⟨h₁, h₂, h₃, h₄⟩

/-- A host runs only systems that a signed configuration contains for it. -/
theorem runs_signed {system : System} (started : system ∈ (Host.after signed name actions).started) :
    ∃ c, signed c ∧ c.number = system.number ∧ c.systems.lookup name = some system.path :=
  have h := host_invariant (signed := signed) (name := name) (actions := actions)
  (h.2.1 system (h.2.2.2 system started)).2.2

/-- A host installs systems in the order of their numbers, and only one system for each number. -/
theorem installs_increase : (Host.after signed name actions).installed.Pairwise fun a b =>
    a.number ≤ b.number ∧ (a.number = b.number → a = b) :=
  host_invariant.2.2.1

/-! ## Examples -/

namespace Host.Example

/-- The configurations with the systems `a`, `b` and `c` are signed. -/
def valid (c : Configuration) : Bool := c.systems.lookup "server" ∈ ["a", "b", "c"].map some
def configuration (number : Nat) (path : String) : Configuration := ⟨number, [("server", path)], []⟩

/-- Both systems run, and the first one again if the second one does not start. -/
example : (Host.after valid "server" [.receive (configuration 1 "a"), .install, .start 0,
    .receive (configuration 2 "b"), .install, .start 1, .start 0]).started = [⟨1, "a"⟩, ⟨2, "b"⟩, ⟨1, "a"⟩] := by decide

/-- A configuration without a signature, an earlier one, and another one with the same number are ignored. -/
example : let host := Host.after valid "server" [.receive (configuration 2 "b"), .install]
    ∀ ignored ∈ [configuration 3 "forged", configuration 1 "a", configuration 2 "c"],
      host.act valid "server" (.receive ignored) = host := by decide

end Host.Example

end Locket
