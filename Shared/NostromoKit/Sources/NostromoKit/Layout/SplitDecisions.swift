// NostromoKit — SplitDecisions.swift
//
// Hudson's pure split decisions under the names Nostromo has always used. The
// logic lives in Hudson (`RenderPlan.swift`, `RatioSolver.swift`,
// `RatioPersistencePolicy.swift`, `RatioApplicationAudit.swift`); these
// aliases keep the macOS callers and tests unchanged.
#if canImport(Hudson)

import Hudson

public typealias PaneRenderPlan = Hudson.PaneRenderPlan
public typealias RatioSolver = Hudson.RatioSolver
public typealias RatioPersistencePolicy = Hudson.RatioPersistencePolicy
public typealias RatioApplicationAudit = Hudson.RatioApplicationAudit

#endif
