import AppKit
import Combine
import NostromoKit
import SwiftUI
import os

private let log = Logger(subsystem: "com.hammer.nostromo", category: "mother-view")

// MARK: - Mock data (layout dev aid — replaced by live AppStore data on arrival)

private let mockJobs: [MotherJob] = [
    MotherJob(
        id: "abc123def456", state: "running",
        repo: "carefeed", isolation: "worktree",
        title: "Add authentication middleware to API endpoints",
        createdAt: Date().addingTimeInterval(-680),
        startedAt:  Date().addingTimeInterval(-660),
        finishedAt: nil,
        planPath: "/Users/hammer/.claude/plans/auth-middleware.md",
        question: nil, pausedReason: nil, adherenceStatus: "green", currentTier: "sonnet"
    ),
    MotherJob(
        id: "bcd234efg567", state: "awaiting",
        repo: "carefeed", isolation: "none",
        title: "Refactor Schedule A export for CMS chain awareness",
        createdAt: Date().addingTimeInterval(-120),
        startedAt:  Date().addingTimeInterval(-90),
        finishedAt: nil,
        planPath: nil,
        question: "Should I preserve existing CSV column order?",
        pausedReason: "awaiting user input", adherenceStatus: nil, currentTier: "sonnet"
    ),
    MotherJob(
        id: "cde345fgh678", state: "queued",
        repo: "nostromo", isolation: "none",
        title: "Write unit tests for NostromodClient reconnect logic",
        createdAt: Date().addingTimeInterval(-30),
        startedAt: nil, finishedAt: nil,
        planPath: "/Users/hammer/.claude/plans/ipc-tests.md",
        question: nil, pausedReason: nil, adherenceStatus: nil, currentTier: nil
    ),
    MotherJob(
        id: "def456ghi789", state: "failed",
        repo: "carefeed", isolation: "worktree",
        title: "Migrate users table to add soft deletes",
        createdAt: Date().addingTimeInterval(-3600),
        startedAt:  Date().addingTimeInterval(-3550),
        finishedAt: Date().addingTimeInterval(-3200),
        planPath: nil, question: nil, pausedReason: nil, adherenceStatus: "red",
        currentTier: "opus"
    ),
    MotherJob(
        id: "efg567hij890", state: "succeeded",
        repo: "carefeed", isolation: "none",
        title: "Fix nil crash in ActivityFeed when events arrive OOO",
        createdAt: Date().addingTimeInterval(-7200),
        startedAt:  Date().addingTimeInterval(-7150),
        finishedAt: Date().addingTimeInterval(-6900),
        planPath: nil, question: nil, pausedReason: nil, adherenceStatus: "green",
        currentTier: "sonnet"
    ),
]

// MARK: - MotherView

/// Mother job queue dashboard.
///
/// Layout:
///   Counts strip  — 36px top bar: running / queued / awaiting / failed
///   Content area  — horizontal split: job list (fixed 280px) | divider | job detail
class MotherView: NSView {

    private let countsStrip = MotherCountsStrip()
    /// The quota windows, the gate badge and the gate control; zero height unless Mother sends a quota block.
    private let quotaStrip  = MotherQuotaStrip()
    private let limiterStrip = MotherLimiterStrip()
    /// One line under the strip; zero height unless the "staying quiet" note is raised.
    private let notifyNote  = MotherNotifyNoteRow()
    /// "Session notices off": zero height unless the global switch is off.
    private let offStrip    = MotherNoticesOffStrip()
    private let jobList     = MotherJobList()
    /// Right-hand side: exactly one thing, the selected job's detail or the "Select a job" empty state.
    /// The job list is the navigation; there are no tabs.
    let detailContainer = MotherDetailContainer()
    private let emptyDetail = MotherEmptyDetailView()
    /// My open PRs: what the right side shows with no job selected, when the daemon publishes them.
    let overviewView = AuthoredPrsOverviewView()
    /// A detail per job the reader has viewed, so each keeps its draft, segment, scroll and log position
    /// while another job is on show. Only the selected one is in the view hierarchy and running.
    private var jobDetails: [String: MotherJobDetail] = [:]
    /// Job ids in the order they were last viewed, most recent last. Drives eviction.
    private var viewOrder: [String] = []
    private var latestJobs: [MotherJob] = []
    private var pendingSelection: DispatchWorkItem?

    /// The job whose detail is on show. A selected job that leaves the queue (archived, pruned) stays
    /// selected: its detail shows the ended state until the reader picks another job.
    private(set) var selectedJobId: String?
    /// The detail on show, nil while the empty state is.
    var shownDetail: MotherJobDetail? { selectedJobId.flatMap { jobDetails[$0] } }
    func cachedDetail(for jobId: String) -> MotherJobDetail? { jobDetails[jobId] }
    var cachedDetailCount: Int { jobDetails.count }

    /// How many viewed details are kept. Details with an unsent draft are kept regardless.
    static var maxCachedDetails = 8
    /// Arrow keys move the list selection one row per press; a detail is built only once the presses
    /// stop for this long. 0 applies every selection at once.
    static var selectionCoalescing: TimeInterval = 0.05

    /// Posted after `requestedJobId` is set, to select that job in a Mother view that exists.
    static let openJobNotification = Notification.Name("nostromo.mother.openJob")
    /// A job to select as soon as a Mother view has it in its list (a "queued as Mother job"
    /// marker was clicked). Cleared once selected.
    static var requestedJobId: String?

    /// Posted after `requestedFilterTag` is set ("Show My Jobs"), for the Mother view in the key window.
    static let showJobsNotification = Notification.Name("nostromo.mother.showJobs")
    /// The focus tag whose jobs a Mother view should filter to. Cleared once applied.
    static var requestedFilterTag: String?
    private static var requestGeneration = 0
    /// How long an unconsumed "Show My Jobs" request stays pending.
    static var requestLifetime: TimeInterval = 1.0

    /// "Show My Jobs": record the tag, let the caller switch the window to the Mother focus (so a Mother
    /// view created by the switch finds the tag), then tell the Mother views to look.
    static func requestShowJobs(tag: String, afterRequest switchToMother: () -> Void) {
        requestedFilterTag = tag
        switchToMother()
        NotificationCenter.default.post(name: showJobsNotification, object: nil)
        // Views apply on the main queue (the sinks hop there; a new view applies when it joins a window), so
        // give them a moment, then drop a request nobody consumed: a later view must not apply a filter nobody asked for.
        requestGeneration += 1
        let generation = requestGeneration
        DispatchQueue.main.asyncAfter(deadline: .now() + requestLifetime) {
            if generation == requestGeneration { requestedFilterTag = nil }
        }
    }

    /// Posted after a "Show My PRs" request is recorded, for the Mother view in the key window.
    static let showOverviewNotification = Notification.Name("nostromo.mother.showOverview")
    private static var overviewRequested = false
    private static var overviewRequestGeneration = 0

    /// "Show My PRs" (⌘0): record the request, let the caller switch the window to the Mother focus (so a
    /// Mother view created by the switch finds it), then tell the Mother views to look. Same shape as
    /// `requestShowJobs`.
    static func requestShowOverview(afterRequest switchToMother: () -> Void) {
        overviewRequested = true
        switchToMother()
        NotificationCenter.default.post(name: showOverviewNotification, object: nil)
        overviewRequestGeneration += 1
        let generation = overviewRequestGeneration
        DispatchQueue.main.asyncAfter(deadline: .now() + requestLifetime) {
            if generation == overviewRequestGeneration { overviewRequested = false }
        }
    }

    private var cancellables = Set<AnyCancellable>()

    override init(frame: NSRect) { super.init(frame: frame); setup() }
    required init?(coder: NSCoder) { super.init(coder: coder); setup() }

    /// `storageKey` (the focus window's id) is where the list width is remembered; the app's windows set
    /// neither an autosave name nor an identifier, so without it nothing would be stored.
    convenience init(frame: NSRect = .zero, storageKey: String?) {
        self.init(frame: frame)
        self.storageKey = storageKey
    }


    private func setup() {
        wantsLayer = true
        layer?.backgroundColor = nil   // the pane's wash (PaneWashView) is the background

        // 1px vertical divider between list and detail
        let divider = NSView()
        divider.wantsLayer = true
        divider.layer?.backgroundColor = Theme.borderInactive.cgColor

        let handle = listDivider
        handle.currentWidth = { [weak self] in self?.listColumnWidth ?? MotherListWidth.defaultWidth }
        handle.onResize = { [weak self] in self?.setListWidth($0) }
        handle.onCommit = { [weak self] in self?.rememberListWidth() }

        for v in [countsStrip, quotaStrip, limiterStrip, notifyNote, offStrip, jobList, divider, detailContainer, handle] as [NSView] {
            v.translatesAutoresizingMaskIntoConstraints = false
            addSubview(v)
        }

        NSLayoutConstraint.activate([
            // Counts strip — full width, fixed height, anchored to top
            countsStrip.topAnchor.constraint(equalTo: topAnchor),
            countsStrip.leadingAnchor.constraint(equalTo: leadingAnchor),
            countsStrip.trailingAnchor.constraint(equalTo: trailingAnchor),
            countsStrip.heightAnchor.constraint(equalToConstant: 36),

            // Quota strip — under the counts, zero height while Mother sends no quota block
            quotaStrip.topAnchor.constraint(equalTo: countsStrip.bottomAnchor),
            quotaStrip.leadingAnchor.constraint(equalTo: leadingAnchor),
            quotaStrip.trailingAnchor.constraint(equalTo: trailingAnchor),

            // Limiter line — under the quota strip, zero height while Mother sends no limiter block or it is off
            limiterStrip.topAnchor.constraint(equalTo: quotaStrip.bottomAnchor),
            limiterStrip.leadingAnchor.constraint(equalTo: leadingAnchor),
            limiterStrip.trailingAnchor.constraint(equalTo: trailingAnchor),

            // Note row — full width, zero height unless raised
            notifyNote.topAnchor.constraint(equalTo: limiterStrip.bottomAnchor),
            notifyNote.leadingAnchor.constraint(equalTo: leadingAnchor),
            notifyNote.trailingAnchor.constraint(equalTo: trailingAnchor),

            // Off strip — under the note row, zero height unless the global switch is off
            offStrip.topAnchor.constraint(equalTo: notifyNote.bottomAnchor),
            offStrip.leadingAnchor.constraint(equalTo: leadingAnchor),
            offStrip.trailingAnchor.constraint(equalTo: trailingAnchor),

            // Job list — left pane; its width is `listWidth`, changed only through `listWidthConstraint`
            jobList.topAnchor.constraint(equalTo: offStrip.bottomAnchor),
            jobList.leadingAnchor.constraint(equalTo: leadingAnchor),
            listWidthConstraint,
            jobList.bottomAnchor.constraint(equalTo: bottomAnchor),

            // Drag handle — a 6 pt grab area centred on the divider
            handle.topAnchor.constraint(equalTo: divider.topAnchor),
            handle.bottomAnchor.constraint(equalTo: divider.bottomAnchor),
            handle.centerXAnchor.constraint(equalTo: divider.centerXAnchor),
            handle.widthAnchor.constraint(equalToConstant: MotherListDivider.hitWidth),

            // Divider — 1px, full height of content area
            divider.topAnchor.constraint(equalTo: offStrip.bottomAnchor),
            divider.leadingAnchor.constraint(equalTo: jobList.trailingAnchor),
            divider.widthAnchor.constraint(equalToConstant: 1),
            divider.bottomAnchor.constraint(equalTo: bottomAnchor),

            // Job detail — fills the remaining width
            detailContainer.topAnchor.constraint(equalTo: offStrip.bottomAnchor),
            detailContainer.leadingAnchor.constraint(equalTo: divider.trailingAnchor),
            detailContainer.trailingAnchor.constraint(equalTo: trailingAnchor),
            detailContainer.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
        detailContainer.install(emptyDetail)
        detailContainer.install(overviewView)
        overviewView.isHidden = true
        detailContainer.setAccessibilityLabel(Self.emptyAccessibilityLabel)
        overviewView.onOpenJob = { [weak self] id in self?.openJobFromOverview(id) }
        jobList.onSelectOverview = { [weak self] in self?.showOverview() }

        // The pinned Overview row and the right side follow whether the daemon publishes the list.
        Publishers.CombineLatest(AppStore.shared.$authoredPrsSupported, AppStore.shared.$authoredPrs)
            .sink { [weak self] supported, snapshot in
                self?.overviewAvailabilityChanged(supported: supported, openCount: snapshot.map { $0.prs.filter { $0.lifecycle == .open }.count } ?? 0)
            }
            .store(in: &cancellables)

        NotificationCenter.default.publisher(for: Self.showOverviewNotification)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.applyRequestedOverview() }
            .store(in: &cancellables)

        // Wire selection. A nil (the selected row left the list) changes nothing: the detail stays.
        jobList.onSelect = { [weak self] job in
            guard let job else { return }
            self?.listDidSelect(job)
        }

        NotificationCenter.default.publisher(for: Self.openJobNotification)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.openRequestedJob(in: AppStore.shared.motherJobs) }
            .store(in: &cancellables)

        // "Show My Jobs": applied by the Mother view in the key window only, so each window keeps its own filter.
        NotificationCenter.default.publisher(for: Self.showJobsNotification)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.applyRequestedFilter() }
            .store(in: &cancellables)

        AppStore.shared.$motherAnnotations
            .receive(on: DispatchQueue.main)
            .sink { [weak self] annotations in self?.jobList.update(annotations: annotations) }
            .store(in: &cancellables)

        // A rename or removal reaches rows and detail lines in the same run-loop turn as the publish.
        jobList.onOriginsChanged = { [weak self] in self?.refreshDetailOrigins() }

        // Live data — empty state shows until first jobs arrive
        AppStore.shared.$motherJobs
            .receive(on: DispatchQueue.main)
            .sink { [weak self] jobs in self?.jobsDidChange(jobs) }
            .store(in: &cancellables)
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        applyRequestedFilter()
        applyRequestedOverview()
        restoreListWidth()
    }

    override func layout() {
        // The detail never gets narrower than its minimum when the window shrinks.
        applyListWidth()
        super.layout()
    }

    // MARK: - Resizable list column

    /// Where the per-window list width is remembered. Tests swap in a throwaway suite.
    static var widthDefaults: UserDefaults = .standard

    /// The width the reader asked for (default 280 pt). The constraint holds it clamped to the current bounds.
    private(set) var listWidth: CGFloat = MotherListWidth.defaultWidth
    let listDivider = MotherListDivider()
    private lazy var listWidthConstraint = jobList.widthAnchor.constraint(equalToConstant: MotherListWidth.defaultWidth)

    /// The width the list column has right now.
    var listColumnWidth: CGFloat { listWidthConstraint.constant }

    /// Live dragging calls this: it only changes the width constraint.
    func setListWidth(_ width: CGFloat) {
        listWidth = MotherListWidth.clamp(width, viewWidth: bounds.width > 0 ? bounds.width : .greatestFiniteMagnitude)
        applyListWidth()
    }

    private func applyListWidth() {
        let shown = bounds.width > 0 ? MotherListWidth.clamp(listWidth, viewWidth: bounds.width) : listWidth
        if listWidthConstraint.constant != shown { listWidthConstraint.constant = shown }
    }

    /// The id the view was built with, else `window.frameAutosaveName`, else the window's identifier; nil
    /// when there is none of them (the width is then not remembered).
    private(set) var storageKey: String?

    private var listWidthWindowKey: String? {
        if let key = storageKey, !key.isEmpty { return key }
        if let name = window?.frameAutosaveName, !name.isEmpty { return name }
        if let id = window?.identifier?.rawValue, !id.isEmpty { return id }
        return nil
    }

    func rememberListWidth() {
        guard let key = listWidthWindowKey else { return }
        MotherListWidth.store(listWidth, in: Self.widthDefaults, windowKey: key)
    }

    private func restoreListWidth() {
        guard let key = listWidthWindowKey,
              let stored = MotherListWidth.stored(in: Self.widthDefaults, windowKey: key) else { return }
        listWidth = stored
        applyListWidth()
    }

    private func applyRequestedFilter() {
        jobList.applyShowJobsRequest(isKeyWindow: window?.isKeyWindow == true)
    }

    private func refreshDetailOrigins() {
        for (id, detail) in jobDetails { applyOrigin(to: detail, jobId: id) }
    }

    private func applyOrigin(to detail: MotherJobDetail, jobId: String) {
        let origin = jobList.originDisplay(forJobId: jobId)
        let tag = origin.isClickable ? origin.focusTag : nil
        detail.setOrigin(origin, onTap: tag.map { tag in { [weak jobList] in jobList?.openFocus(tag: tag) } })
        detail.setNotices(jobList.noticeSection(forJobId: jobId, origin: origin))
    }

    private func jobsDidChange(_ jobs: [MotherJob]) {
        log.debug("live jobs: \(jobs.count, privacy: .public)")
        latestJobs = jobs
        jobList.update(jobs)
        openRequestedJob(in: jobs)
        // Keep every viewed detail current, shown or not. A job that left the queue (archived,
        // pruned) keeps showing its ended state rather than vanishing under the reader.
        // `update` applies only what changed: it never clears the reader's draft or moves their log.
        // It also refreshes the DEPENDS ON rows, so a dependency's state change reaches a dependent
        // whose own JSON did not change.
        for (id, detail) in jobDetails {
            detail.update(jobs.first { $0.id == id })
        }
        if let id = selectedJobId { refreshAccessibilityLabel(for: jobs.first { $0.id == id }) }
    }

    /// `jobs` is passed in: a `@Published` sink runs before the property holds the new value.
    func openRequestedJob(in jobs: [MotherJob]) {
        guard let id = Self.requestedJobId, let job = jobs.first(where: { $0.id == id }) else { return }
        Self.requestedJobId = nil
        jobList.select(jobId: job.id)
        showJob(job)
    }

    /// Sets the `From:` filter directly (a seam for tests: the request path needs a key window).
    func setOriginFilter(_ selection: MotherOriginSelection) { jobList.setFilter(selection) }

    /// The ids the list currently shows (what the `From:` filter lets through).
    var listedJobIds: Set<String> { jobList.visibleJobIds }

    /// A dependency row was pressed: select that job in the list and show it, resetting a `From:` filter that hides it.
    func openDependency(_ id: String) {
        guard let job = latestJobs.first(where: { $0.id == id }) else { return }
        if !jobList.visibleJobIds.contains(id) { jobList.showAll() }
        jobList.select(jobId: id)
        showJob(job)
    }

    /// The list's selection changed (a click or an arrow key). Rapid changes are coalesced so only the
    /// last row's detail is built.
    func listDidSelect(_ job: MotherJob) {
        pendingSelection?.cancel()
        pendingSelection = nil
        guard job.id != selectedJobId else { return }
        guard Self.selectionCoalescing > 0 else { showJob(job); return }
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.pendingSelection = nil
            self.showJob(self.latestJobs.first { $0.id == job.id } ?? job)
        }
        pendingSelection = item
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.selectionCoalescing, execute: item)
    }

    /// Replace what the right-hand side shows with `job`'s detail. Selecting the job already shown does nothing.
    private func showJob(_ job: MotherJob) {
        pendingSelection?.cancel()
        pendingSelection = nil
        guard job.id != selectedJobId else { return }

        if let old = shownDetail {
            old.setShown(false)
            old.removeFromSuperview()
        }
        selectedJobId = job.id

        let detail: MotherJobDetail
        if let cached = jobDetails[job.id] {
            detail = cached
            detail.update(job)
        } else {
            detail = MotherJobDetail(host: AppStore.shared)
            detail.dependencyLookup = { [weak self] id in self?.latestJobs.first { $0.id == id } }
            detail.onOpenDependency = { [weak self] id in self?.openDependency(id) }
            detail.select(job)
            applyOrigin(to: detail, jobId: job.id)
            jobDetails[job.id] = detail
        }
        detailContainer.install(detail)
        emptyDetail.isHidden = true
        overviewView.isHidden = true
        detail.setShown(true)

        viewOrder.removeAll { $0 == job.id }
        viewOrder.append(job.id)
        evictOldDetails()
        refreshAccessibilityLabel(for: job)
    }

    // MARK: - My open PRs

    /// Whether the right side shows the Overview: no job selected and the daemon publishes the list.
    var isShowingOverview: Bool { selectedJobId == nil && overviewSupported }
    /// Whether the daemon publishes the list, as of the last publish (a sink runs before the store holds the value).
    private var overviewSupported = false
    /// Whether the job list has its pinned Overview row.
    var hasPinnedOverviewRow: Bool { jobList.hasOverviewRow }
    /// The open-PR count in the pinned Overview row's pill; nil when there is no row.
    var pinnedOverviewCount: Int? { jobList.overviewOpenCount }

    /// The Overview row was selected (or ⌘0 asked for it): no job is selected any more.
    func showOverview() {
        pendingSelection?.cancel()
        pendingSelection = nil
        guard overviewSupported else { return }
        if let old = shownDetail {
            old.setShown(false)
            old.removeFromSuperview()
        }
        selectedJobId = nil
        jobList.select(jobId: MotherJobListViewModel.overviewId)
        updateRightSide()
    }

    private func overviewAvailabilityChanged(supported: Bool, openCount: Int) {
        overviewSupported = supported
        jobList.setOverview(openCount: supported ? openCount : nil)
        updateRightSide()
    }

    /// Exactly one of the job detail, the Overview and "Select a job" shows.
    private func updateRightSide() {
        let showOverview = isShowingOverview
        overviewView.isHidden = !showOverview
        emptyDetail.isHidden = selectedJobId != nil || showOverview
        if selectedJobId == nil {
            detailContainer.setAccessibilityLabel(showOverview ? Self.overviewAccessibilityLabel : Self.emptyAccessibilityLabel)
        }
    }

    /// A Mother job id in a PR row was pressed: select that job, as a "queued as Mother job" marker does.
    private func openJobFromOverview(_ id: String) {
        MotherView.requestedJobId = id
        openRequestedJob(in: latestJobs.isEmpty ? AppStore.shared.motherJobs : latestJobs)
    }

    /// Applies a pending "Show My PRs" request, only in the key window (each window keeps its own view).
    func applyRequestedOverview(isKeyWindow: Bool? = nil) {
        guard Self.overviewRequested, isKeyWindow ?? (window?.isKeyWindow == true) else { return }
        Self.overviewRequested = false
        showOverview()
        // The switch to this focus may still be settling: put the keyboard on the list once it has.
        DispatchQueue.main.async { [weak self] in self?.overviewView.focusList() }
    }

    static let overviewAccessibilityLabel = "My open PRs"

    /// Keep the most recently viewed details; one with an unsent draft is never dropped.
    private func evictOldDetails() {
        while jobDetails.count > Self.maxCachedDetails,
              let victim = viewOrder.first(where: { $0 != selectedJobId && jobDetails[$0]?.hasDraft != true }) {
            viewOrder.removeAll { $0 == victim }
            if let detail = jobDetails.removeValue(forKey: victim) {
                detail.setShown(false)
                detail.select(nil)   // stop its log timer and watchers
            }
        }
    }

    static let emptyAccessibilityLabel = "No job selected"

    private func refreshAccessibilityLabel(for job: MotherJob?) {
        guard let job else {
            // The job left the queue: the detail still names it.
            detailContainer.setAccessibilityLabel("Job detail: \(selectedJobId ?? "")")
            return
        }
        detailContainer.setAccessibilityLabel("Job detail: \(job.title.isEmpty ? job.id : job.title)")
    }
}

// MARK: - MotherDetailContainer

/// The Mother view's right-hand side: holds the one view that is showing, clipped to its bounds.
final class MotherDetailContainer: NSView {
    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.masksToBounds = true
        setAccessibilityRole(.group)
        setAccessibilityElement(true)
        setContentHuggingPriority(.init(1), for: .horizontal)
        setContentHuggingPriority(.init(1), for: .vertical)
        setContentCompressionResistancePriority(.init(1), for: .horizontal)
        setContentCompressionResistancePriority(.init(1), for: .vertical)
    }
    required init?(coder: NSCoder) { fatalError() }

    /// Pin `view` to all four edges.
    func install(_ view: NSView) {
        view.translatesAutoresizingMaskIntoConstraints = false
        addSubview(view)
        NSLayoutConstraint.activate([
            view.topAnchor.constraint(equalTo: topAnchor),
            view.leadingAnchor.constraint(equalTo: leadingAnchor),
            view.trailingAnchor.constraint(equalTo: trailingAnchor),
            view.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
    }
}

// MARK: - MotherEmptyDetailView

/// The right-hand placeholder while no job is selected.
private class MotherEmptyDetailView: NSView {
    override init(frame: NSRect) {
        super.init(frame: frame)
        let label = NSTextField(labelWithString: "Select a job")
        label.font = .systemFont(ofSize: 13)
        label.textColor = Theme.fgMuted
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.centerXAnchor.constraint(equalTo: centerXAnchor),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }
    required init?(coder: NSCoder) { fatalError() }
}

// MARK: - MotherCountsStrip

class MotherCountsStrip: NSView {

    private let chips = MotherCountsChips()
    private let daemonLabel = NSTextField.boundedLabel("", maxLines: 1, truncating: true)
    private let startButton = NSButton()
    /// The global notice switch, at the right of the strip.
    let bell = MotherNoticeBell()
    /// The daemon's refusal of a notice switch, one line next to the bell.
    let refusalLabel = NSTextField.boundedLabel("", maxLines: 1, truncating: true)
    private var cancellables = Set<AnyCancellable>()

    override init(frame: NSRect) {
        super.init(frame: frame)

        wantsLayer = true
        layer?.backgroundColor = nil  // a full-width header of the pane: the wash shows

        // Visible bottom border
        let border = NSView()
        border.wantsLayer = true
        border.layer?.backgroundColor = Theme.borderInactive.cgColor
        border.translatesAutoresizingMaskIntoConstraints = false
        addSubview(border)
        NSLayoutConstraint.activate([
            border.leadingAnchor.constraint(equalTo: leadingAnchor),
            border.trailingAnchor.constraint(equalTo: trailingAnchor),
            border.bottomAnchor.constraint(equalTo: bottomAnchor),
            border.heightAnchor.constraint(equalToConstant: 1),
        ])

        chips.translatesAutoresizingMaskIntoConstraints = false
        addSubview(chips)
        NSLayoutConstraint.activate([
            chips.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 16),
            chips.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])

        // Daemon status, right-aligned: a dot + label, and a Start button when it is down.
        daemonLabel.font = .systemFont(ofSize: 10)
        daemonLabel.translatesAutoresizingMaskIntoConstraints = false
        startButton.title = "Start"
        startButton.bezelStyle = .inline
        startButton.font = .systemFont(ofSize: 10, weight: .medium)
        startButton.target = self
        startButton.action = #selector(startDaemon)
        startButton.isHidden = true
        startButton.translatesAutoresizingMaskIntoConstraints = false
        refusalLabel.font = .systemFont(ofSize: 10)
        refusalLabel.textColor = Theme.amber
        refusalLabel.isHidden = true
        refusalLabel.translatesAutoresizingMaskIntoConstraints = false
        refusalLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        AppStore.shared.$motherNoticeRefusal
            .receive(on: DispatchQueue.main)
            .sink { [weak self] line in
                self?.refusalLabel.stringValue = line ?? ""
                self?.refusalLabel.toolTip = line
                self?.refusalLabel.isHidden = line == nil
            }
            .store(in: &cancellables)
        let daemonStack = NSStackView(views: [refusalLabel, bell, daemonLabel, startButton])
        daemonStack.orientation = .horizontal
        daemonStack.spacing = 10
        daemonStack.alignment = .centerY
        daemonStack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(daemonStack)   // hidden Start is detached by the stack, so the label sits flush right
        NSLayoutConstraint.activate([
            daemonStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -14),
            daemonStack.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
        renderDaemon(AppStore.shared.motherDaemon)
        AppStore.shared.$motherDaemon
            .receive(on: DispatchQueue.main)
            .sink { [weak self] d in self?.renderDaemon(d) }
            .store(in: &cancellables)

        // Render immediately with zeros, then live updates. The "needs you" chip reads the
        // app-wide aggregator, so the strip and the Dock badge agree.
        render(AppStore.shared.motherStatus, needsYou: AppStore.shared.needsYou.mother)
        AppStore.shared.$motherStatus
            .combineLatest(AppStore.shared.$needsYou)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] s, needsYou in self?.render(s, needsYou: needsYou.mother) }
            .store(in: &cancellables)
    }

    required init?(coder: NSCoder) { fatalError() }

    @objc private func startDaemon() { AppStore.shared.startMotherDaemon() }

    private func renderDaemon(_ d: MotherDaemonState) {
        let color: NSColor
        switch d {
        case .running:     color = Theme.sage
        case .stopped:     color = Theme.redSweater
        default:           color = Theme.fgMuted
        }
        let dot = NSAttributedString(string: "● ", attributes: [.foregroundColor: color, .font: NSFont.systemFont(ofSize: 9)])
        let text = NSAttributedString(string: d.label, attributes: [.foregroundColor: Theme.fgMuted, .font: NSFont.systemFont(ofSize: 10)])
        let all = NSMutableAttributedString(attributedString: dot)
        all.append(text)
        daemonLabel.attributedStringValue = all
        if case .running(let detail) = d, !detail.isEmpty { daemonLabel.toolTip = detail } else { daemonLabel.toolTip = nil }
        startButton.isHidden = !d.isStopped
    }

    private func render(_ s: MotherStatus, needsYou: Int) {
        var shown = s
        shown.needsYou = needsYou
        chips.render(shown)
    }
}

// MARK: - MotherNoticeBell

/// "Notify sessions: On / Off", the global notice switch. A press runs `HumanGesture.permit` and then
/// sends the flipped value; the bell redraws only when the daemon's `mother_notice_state` says so.
/// Hidden until the daemon has reported a state.
final class MotherNoticeBell: NSButton {
    var switches = MotherNoticeSwitches()
    private var cancellables = Set<AnyCancellable>()

    override init(frame: NSRect) {
        super.init(frame: frame)
        isBordered = false
        imagePosition = .imageOnly
        setButtonType(.momentaryChange)
        target = self
        action = #selector(pressed)
        translatesAutoresizingMaskIntoConstraints = false
        widthAnchor.constraint(equalToConstant: 22).isActive = true
        render(AppStore.shared.motherNoticeState)
        AppStore.shared.$motherNoticeState
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.render($0) }
            .store(in: &cancellables)
    }

    required init?(coder: NSCoder) { fatalError() }

    /// What the bell shows now: the daemon's value, On when it has reported none.
    private(set) var isOn = true

    private func render(_ state: MotherNoticeStateWire?) {
        isHidden = state == nil
        isOn = state?.enabled ?? true
        let word = isOn ? "On" : "Off"
        let symbol = isOn ? "bell" : "bell.slash"
        image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
        contentTintColor = isOn ? Theme.fgMuted : Theme.amber
        toolTip = "Notify sessions: \(word). Click to turn \(isOn ? "off" : "on")."
        setAccessibilityLabel("Notify sessions")
        setAccessibilityValue(word)
    }

    @objc func pressed() {
        switches.setGlobal(enabled: !isOn, control: self)
    }
}

// MARK: - MotherNoticesOffStrip

/// "Session notices off": a muted line under the counts strip while the global switch is off.
final class MotherNoticesOffStrip: NSView {
    static let visibleHeight: CGFloat = 24
    static let text = "Session notices off"
    static let spokenText = "Session notices are off. Sessions are not told about their jobs."

    let label = NSTextField(labelWithString: MotherNoticesOffStrip.text)
    private var heightConstraint: NSLayoutConstraint!
    private var cancellables = Set<AnyCancellable>()

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.backgroundColor = NSColor(white: 0.13, alpha: 1).cgColor
        label.font = .systemFont(ofSize: 11)
        label.textColor = Theme.fgMuted
        label.lineBreakMode = .byTruncatingTail
        label.maximumNumberOfLines = 1
        label.toolTip = Self.spokenText
        label.setAccessibilityLabel(Self.spokenText)
        label.translatesAutoresizingMaskIntoConstraints = false
        label.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        addSubview(label)
        heightConstraint = heightAnchor.constraint(equalToConstant: 0)
        NSLayoutConstraint.activate([
            heightConstraint,
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 16),
            label.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -16),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
        apply(AppStore.shared.motherNoticeState)
        AppStore.shared.$motherNoticeState
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.apply($0) }
            .store(in: &cancellables)
    }

    required init?(coder: NSCoder) { fatalError() }

    private func apply(_ state: MotherNoticeStateWire?) {
        let off = state?.enabled == false
        isHidden = !off
        heightConstraint.constant = off ? Self.visibleHeight : 0
    }
}

// MARK: - MotherNotifyNoteRow

/// "Mother is staying quiet because Nostromo is open, but Nostromo can't show notifications."
/// One dismissible line below the counts strip. Hidden at zero height unless the store raised it.
private final class MotherNotifyNoteRow: NSView {
    private static let visibleHeight: CGFloat = 24

    private let label = NSTextField(labelWithString: MotherNotifyNote.text)
    private let dismissButton = NSButton()
    private var heightConstraint: NSLayoutConstraint!
    private var cancellables = Set<AnyCancellable>()

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.backgroundColor = NSColor(white: 0.13, alpha: 1).cgColor

        label.font = .systemFont(ofSize: 11)
        label.textColor = Theme.amber
        label.lineBreakMode = .byTruncatingTail
        label.maximumNumberOfLines = 1
        label.toolTip = MotherNotifyNote.text
        label.translatesAutoresizingMaskIntoConstraints = false
        label.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        dismissButton.title = "Dismiss"
        dismissButton.bezelStyle = .inline
        dismissButton.font = .systemFont(ofSize: 10, weight: .medium)
        dismissButton.target = self
        dismissButton.action = #selector(dismiss)
        dismissButton.setAccessibilityLabel("Dismiss the notifications note")
        dismissButton.translatesAutoresizingMaskIntoConstraints = false

        addSubview(label)
        addSubview(dismissButton)
        heightConstraint = heightAnchor.constraint(equalToConstant: 0)
        NSLayoutConstraint.activate([
            heightConstraint,
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 16),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
            label.trailingAnchor.constraint(lessThanOrEqualTo: dismissButton.leadingAnchor, constant: -10),
            dismissButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -14),
            dismissButton.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])

        apply(visible: AppStore.shared.motherNotifyNoteVisible)
        AppStore.shared.$motherNotifyNoteVisible
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.apply(visible: $0) }
            .store(in: &cancellables)
    }

    required init?(coder: NSCoder) { fatalError() }

    private func apply(visible: Bool) {
        isHidden = !visible
        heightConstraint.constant = visible ? Self.visibleHeight : 0
    }

    @objc private func dismiss() { AppStore.shared.dismissMotherNotifyNote() }
}

// MARK: - MotherJobListViewModel

final class MotherJobListViewModel: ObservableObject {
    /// Written by the owner to move the list's highlight (nil clears it, so a
    /// row whose tab was closed can be clicked — and so reopened — again).
    @Published var requestedSelection: String?
    @Published var jobs: [MotherJob] = []
    /// Who queued each job (the daemon's note), by job id.
    @Published var annotations: [String: MotherJobAnnotation] = [:]
    /// The open focuses, as of the last `FocusStore` publish.
    @Published private(set) var focuses: [Focus]
    /// The `From:` selection. Belongs to this list (one per window); never persisted.
    @Published var filter: MotherOriginSelection = .all
    var onSelect: ((MotherJob?) -> Void)?
    /// The pinned Overview row's selection id: it is never a job id.
    static let overviewId = "__authored_prs_overview__"
    /// The open-PR count on the pinned Overview row; nil when the daemon does not publish the list (no row).
    @Published var overviewCount: Int?
    /// The pinned Overview row was selected.
    var onSelectOverview: (() -> Void)?
    /// Called after a change that can alter an origin line (annotations, a rename, a removal).
    var onOriginsChanged: (() -> Void)?
    /// Jump to the focus with this tag. Default: select it in the key window.
    var openFocus: (String) -> Void = { tag in
        guard let focus = FocusStore.shared.focuses.first(where: { $0.sessionTag == tag }) else { return }
        AppStore.shared.focusSelectionRequests.send(focus)
    }

    /// Bumped by `refreshRelativeTimes()`: the list reads it, so a tick redraws every row.
    @Published private(set) var timeTick = 0
    /// The time relative phrases ("told 4m ago") are measured against. Injected so tests need no clock.
    let clock: () -> Date
    /// How often relative times are redrawn; the coarsest unit they show is a minute.
    static let relativeTimeRefresh: TimeInterval = 60

    private var cancellables = Set<AnyCancellable>()

    init(focusStore: FocusStore = .shared, clock: @escaping () -> Date = Date.init,
         timerEvery interval: TimeInterval? = MotherJobListViewModel.relativeTimeRefresh) {
        self.clock = clock
        focuses = focusStore.focuses
        if let interval {
            Timer.publish(every: interval, tolerance: 5, on: .main, in: .common)
                .autoconnect()
                .sink { [weak self] _ in self?.refreshRelativeTimes() }
                .store(in: &cancellables)
        }
        // No `receive(on:)`: the new names land in the same run-loop turn as the publish. The sink
        // runs before the store property holds the value, so it uses the value it is handed.
        focusStore.$focuses
            .dropFirst()
            .sink { [weak self] focuses in
                self?.focuses = focuses
                self?.onOriginsChanged?()
            }
            .store(in: &cancellables)
    }

    /// Applies a pending "Show My Jobs" request, only if this list's window is the key window. Another
    /// window's list leaves the request (and its own filter) alone.
    func applyShowJobsRequest(isKeyWindow: Bool) {
        guard isKeyWindow, let tag = MotherView.requestedFilterTag else { return }
        MotherView.requestedFilterTag = nil
        filter = .focus(tag: tag)
    }

    /// Redraws rows and the open job's Overview so "told 4m ago" and the tooltips catch up with the clock.
    func refreshRelativeTimes() {
        timeTick += 1
        onOriginsChanged?()
    }

    func setAnnotations(_ new: [String: MotherJobAnnotation]) {
        guard new != annotations else { return }
        annotations = new
        onOriginsChanged?()
    }

    /// The app's current name for a focus tag; nil when it is not an open focus.
    func currentName(forTag tag: String) -> String? {
        focuses.first { $0.sessionTag == tag }?.displayName
    }

    func originDisplay(forJobId id: String) -> MotherOriginDisplay {
        MotherOriginDisplay.make(annotation: annotations[id], currentName: { [self] in currentName(forTag: $0) })
    }

    /// The jobs the list shows, grouped, with the pop-up entries and counts.
    var filtered: MotherJobFilterResult {
        MotherJobFilter.apply(jobs: jobs, annotations: annotations, selection: filter,
                              currentName: { [self] in currentName(forTag: $0) })
    }

    /// `Waiting: <reason>` for a ready or queued job the limiter lists; nil otherwise.
    static func waitText(for job: MotherJob) -> String? {
        if job.state == "queued", let dep = job.depWait { return MotherDependencyPresentation.listLine(for: dep) }
        guard job.state == "ready" || job.state == "queued", let wait = job.limiterWait else { return nil }
        return MotherLimiterPresentation.waitText(wait)
    }

    func rowModel(for job: MotherJob, now: Date? = nil) -> MotherJobRowModel {
        let now = now ?? clock()
        let progress = job.state == "running" || job.state == "awaiting"
            ? MotherProgressLine.make(progress: job.crew.progress, gates: job.crew.gates) : nil
        let origin = originDisplay(forJobId: job.id)
        return MotherJobRowModel(
            id: job.id,
            state: job.state,
            title: FoldTextSanitizer.sanitizeInline(job.title.isEmpty ? job.id : job.title),
            repo: job.repo.isEmpty ? nil : job.repo,
            branch: nil,                     // macOS MotherJob has no branch field
            question: job.question,
            relativeTimestamp: Self.formattedTimestamp(for: job, now: now),
            progressLine: progress?.text,
            attentionBadges: MotherAttentionBadges.make(job.crew.attention).filter { !$0.acked }.map(\.label),
            progressAccessibility: progress?.accessibility,
            showsProgressLine: true,
            origin: origin,
            prNumber: Self.prNumber(fromURL: job.crew.prUrl),
            failureReason: job.failureReason,
            cost: job.costUsd.flatMap { $0.isFinite && $0 >= 0 ? String(format: "$%.2f", $0) : nil },
            noticeMark: MotherNoticeMark.make(notice: annotations[job.id]?.notice,
                                              originName: origin.kind == .focus && origin.isClickable ? origin.name : nil, now: now),
            waitText: Self.waitText(for: job),
            statusLine: job.statusLine
        )
    }

    /// `https://github.com/org/repo/pull/907` → 907.
    static func prNumber(fromURL url: String?) -> Int? {
        guard let url, let range = url.range(of: "/pull/", options: .backwards) else { return nil }
        let digits = url[range.upperBound...].prefix { $0.isNumber }
        return Int(digits)
    }

    /// The row's age: a running job's elapsed time (`12m`, `3d`), otherwise how long ago it last moved
    /// (`4m ago`, `2h ago`). `now` is injected so it never depends on the clock.
    static func formattedTimestamp(for job: MotherJob, now: Date) -> String? {
        if job.state == "running", let started = job.startedAt {
            let secs = max(0, Int(now.timeIntervalSince(started)))
            if secs < 60    { return "\(secs)s" }
            if secs < 3600  { return "\(secs / 60)m" }
            if secs < 86400 { return "\(secs / 3600)h\((secs % 3600) / 60)m" }
            return "\(secs / 86400)d"
        }
        if let date = job.finishedAt ?? job.startedAt ?? job.createdAt {
            let secs = max(0, Int(now.timeIntervalSince(date)))
            if secs < 60    { return "\(secs)s ago" }
            if secs < 3600  { return "\(secs / 60)m ago" }
            if secs < 86400 { return "\(secs / 3600)h ago" }
            return "\(secs / 86400)d"
        }
        return nil
    }
}

// MARK: - MotherJobListSwiftUI

struct MotherJobListSwiftUI: View {
    @ObservedObject var vm: MotherJobListViewModel
    @State private var selectedId: String?

    var body: some View {
        let result = vm.filtered
        let _ = vm.timeTick   // rows are rebuilt on each refresh tick
        VStack(spacing: 0) {
            MotherFromHeader(vm: vm, result: result)
            list(result)
        }
    }

    private func list(_ result: MotherJobFilterResult) -> some View {
        List(selection: $selectedId) {
            if let count = vm.overviewCount {
                Section {
                    MotherOverviewRow(count: count)
                        .listRowInsets(EdgeInsets(top: 0, leading: 8, bottom: 0, trailing: 8))
                        .tag(MotherJobListViewModel.overviewId)
                }
            }
            ForEach(result.groups) { group in
                Section {
                    ForEach(group.jobs, id: \.id) { job in
                        NostromoKit.MotherJobRow(
                            model: vm.rowModel(for: job),
                            onArchive:    { AppStore.shared.archiveJob(job.id) },
                            onCancel:     { AppStore.shared.cancelJob(job.id) },
                            onRetry:      { AppStore.shared.retryJob(job.id) },
                            onForceStart: { AppStore.shared.forceStartJob(job.id) },
                            onOriginTap: originTapAction(for: job),
                            style: .condensed
                        )
                        .listRowInsets(EdgeInsets(top: 0, leading: 8, bottom: 0, trailing: 8))
                        .tag(job.id)
                        .contextMenu {
                            let m = vm.rowModel(for: job)
                            if m.isDone {
                                Button("Archive") { AppStore.shared.archiveJob(job.id) }
                            } else {
                                Button("Cancel Job")     { AppStore.shared.cancelJob(job.id) }
                                Button("Force Start")    { AppStore.shared.forceStartJob(job.id) }
                            }
                            if job.state == "failed" || job.state == "cancelled" {
                                Button("Retry") { AppStore.shared.retryJob(job.id) }
                            }
                        }
                    }
                } header: {
                    // `RUNNING 3`: one compact line.
                    Text(MotherSectionHeader.headerText(state: group.state, count: group.jobs.count))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .padding(.vertical, 1)
                }
            }
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .background(Color.clear)
        .overlay {
            switch result.emptyState {
            case .none:
                EmptyView()
            case .noJobs(let text):
                Text(text)
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 16)
            case .noMatch(let text):
                VStack(spacing: 8) {
                    Text(text)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                    Button("Show all") { vm.filter = .all }
                }
                .padding(.horizontal, 16)
            }
        }
        .onChange(of: selectedId) { _, newId in
            // The request mirrors what is highlighted, so asking for the same row again (the Overview after a
            // job was clicked) is a change SwiftUI reports.
            if vm.requestedSelection != newId { vm.requestedSelection = newId }
            if newId == MotherJobListViewModel.overviewId {
                vm.onSelectOverview?()
            } else {
                vm.onSelect?(vm.jobs.first { $0.id == newId })
            }
        }
        .onChange(of: vm.requestedSelection) { _, id in
            if selectedId != id { selectedId = id }
        }
        // With nothing selected the right side shows the Overview, so its row is the highlighted one.
        .onChange(of: vm.overviewCount != nil) { _, present in
            if present, selectedId == nil { selectedId = MotherJobListViewModel.overviewId }
            if !present, selectedId == MotherJobListViewModel.overviewId { selectedId = nil }
        }
        .onAppear {
            if vm.overviewCount != nil, selectedId == nil { selectedId = MotherJobListViewModel.overviewId }
        }
    }

    /// A clickable origin (an open focus) jumps to that focus; anything else is plain text.
    private func originTapAction(for job: MotherJob) -> (() -> Void)? {
        let origin = vm.originDisplay(forJobId: job.id)
        guard origin.isClickable, let tag = origin.focusTag else { return nil }
        return { vm.openFocus(tag) }
    }
}

/// The pinned first row of the job list: Overview, with the number of open PRs in a pill.
struct MotherOverviewRow: View {
    let count: Int

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "list.bullet")
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Text("Overview")
                .font(.system(size: 13, weight: .medium))
                .lineLimit(1)
            Spacer(minLength: 4)
            AuthoredPrsCountPill(count: count)
        }
        .frame(height: 28)
        .contentShape(Rectangle())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Overview, \(count) open PR\(count == 1 ? "" : "s")")
    }
}

/// `AuthoredPrsChipView` for SwiftUI: the same pill, drawn the same way, wherever a count is shown.
struct AuthoredPrsCountPill: NSViewRepresentable {
    let count: Int

    func makeNSView(context: Context) -> AuthoredPrsChipView { AuthoredPrsChipView(text: "\(count)") }
    func updateNSView(_ view: AuthoredPrsChipView, context: Context) { view.text = "\(count)" }
    func sizeThatFits(_ proposal: ProposedViewSize, nsView: AuthoredPrsChipView, context: Context) -> CGSize? {
        nsView.intrinsicContentSize
    }
}

/// `From: All ▾`, and once something is picked `· N of M` and a clear button. 24 pt, left-aligned.
struct MotherFromHeader: View {
    @ObservedObject var vm: MotherJobListViewModel
    let result: MotherJobFilterResult

    /// The picker's label truncates past this so `× · N of M` always fits a 280 pt list.
    static let pickerMaxWidth: CGFloat = 130

    var body: some View {
        HStack(spacing: 6) {
            Text("From:")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Picker("From", selection: $vm.filter) {
                ForEach(result.entries, id: \.selection) { entry in
                    Text(entry.title).tag(entry.selection)
                }
            }
            .pickerStyle(.menu)
            .labelsHidden()
            .controlSize(.small)
            .frame(minWidth: 0, idealWidth: Self.pickerMaxWidth, maxWidth: Self.pickerMaxWidth, alignment: .leading)
            .layoutPriority(-1)
            .accessibilityLabel("From")
            if vm.filter != .all {
                Text("· \(result.matched) of \(result.total)")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .fixedSize()
                    .layoutPriority(1)
                Button { vm.filter = .all } label: { Image(systemName: "xmark.circle.fill") }
                    .buttonStyle(.plain)
                    .foregroundStyle(.secondary)
                    .fixedSize()
                    .layoutPriority(1)
                    .accessibilityLabel("Show all jobs")
                    .help("Show all jobs")
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 8)
        .frame(height: 24)
    }
}

// MARK: - MotherJobList

private final class MotherJobList: NSView {

    func select(jobId: String) { viewModel.requestedSelection = jobId }
    func showAll() { viewModel.filter = .all }
    var onSelectOverview: (() -> Void)? {
        didSet { viewModel.onSelectOverview = onSelectOverview }
    }
    var hasOverviewRow: Bool { viewModel.overviewCount != nil }
    var overviewOpenCount: Int? { viewModel.overviewCount }
    func setOverview(openCount: Int?) {
        if viewModel.overviewCount != openCount { viewModel.overviewCount = openCount }
    }
    func setFilter(_ selection: MotherOriginSelection) { viewModel.filter = selection }
    var visibleJobIds: Set<String> { Set(viewModel.filtered.groups.flatMap { $0.jobs.map(\.id) }) }

    /// Clear the highlight. `requestedSelection` is usually already nil, which
    /// SwiftUI would not report as a change, so go via a non-matching value.
    func clearSelection() {
        viewModel.requestedSelection = ""
        DispatchQueue.main.async { [weak self] in self?.viewModel.requestedSelection = nil }
    }

    var onSelect: ((MotherJob?) -> Void)? {
        didSet { viewModel.onSelect = onSelect }
    }

    private let viewModel = MotherJobListViewModel()
    var onOriginsChanged: (() -> Void)? {
        didSet { viewModel.onOriginsChanged = onOriginsChanged }
    }
    func applyShowJobsRequest(isKeyWindow: Bool) { viewModel.applyShowJobsRequest(isKeyWindow: isKeyWindow) }
    func originDisplay(forJobId id: String) -> MotherOriginDisplay { viewModel.originDisplay(forJobId: id) }
    func noticeSection(forJobId id: String, origin: MotherOriginDisplay) -> MotherNoticeSectionModel? {
        MotherNoticeSectionModel.make(annotation: viewModel.annotations[id], origin: origin, now: viewModel.clock())
    }
    func openFocus(tag: String) { viewModel.openFocus(tag) }
    func update(annotations: [String: MotherJobAnnotation]) { viewModel.setAnnotations(annotations) }
    private var hostingView: NSHostingView<MotherJobListSwiftUI>!

    override init(frame: NSRect) {
        super.init(frame: frame)
        let swiftUIView = MotherJobListSwiftUI(vm: viewModel)
        hostingView = NSHostingView(rootView: swiftUIView)
        // Sized by the four edge pins below, never by the job rows' own ideal/min size (see
        // `PaneContentNSView.init`: a SwiftUI hosting view's default sizing options can make
        // the whole window content larger than a full-screen window).
        hostingView.sizingOptions = []
        hostingView.appearance = NSAppearance(named: .darkAqua)
        hostingView.translatesAutoresizingMaskIntoConstraints = false
        addSubview(hostingView)

        // Archive All — borderless button pinned to the bottom of the list pane
        let btn = NSButton()
        btn.title        = ""
        btn.isBordered   = false
        btn.bezelStyle   = .rounded
        btn.font         = .systemFont(ofSize: 10)
        btn.attributedTitle = NSAttributedString(
            string: "Archive All",
            attributes: [.foregroundColor: Theme.fgMuted, .font: NSFont.systemFont(ofSize: 10)]
        )
        btn.target = self
        btn.action = #selector(didTapArchiveAll)
        btn.translatesAutoresizingMaskIntoConstraints = false
        addSubview(btn)

        NSLayoutConstraint.activate([
            hostingView.topAnchor.constraint(equalTo: topAnchor),
            hostingView.leadingAnchor.constraint(equalTo: leadingAnchor),
            hostingView.trailingAnchor.constraint(equalTo: trailingAnchor),
            hostingView.bottomAnchor.constraint(equalTo: btn.topAnchor, constant: -8),

            btn.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            btn.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -8),
            btn.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -8),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    func update(_ jobs: [MotherJob]) {
        viewModel.jobs = jobs
    }

    @objc private func didTapArchiveAll() {
        let alert = NSAlert()
        alert.messageText    = "Archive all terminal-state jobs?"
        alert.informativeText = "This archives every succeeded, failed, and cancelled job immediately."
        alert.addButton(withTitle: "Archive All")
        alert.addButton(withTitle: "Cancel")
        // Sheet, not alert.runModal() — a free-floating modal has no window
        // association and can strand on another Space with the main thread
        // blocked waiting on it (looks exactly like a hang).
        guard let window else { return }
        alert.beginSheetModal(for: window) { response in
            if response == .alertFirstButtonReturn {
                AppStore.shared.archiveAllJobs()
            }
        }
    }
}
