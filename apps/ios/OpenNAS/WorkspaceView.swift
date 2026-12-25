import Photos
import QuickLook
import SwiftUI
import UIKit

private enum Destination: String, CaseIterable, Identifiable {
    case files = "Files"
    case photos = "Photos backup"
    case backup = "Backup & Restore"
    case connection = "Connection"

    var id: Self { self }
    var icon: String {
        switch self {
        case .files: return "folder"
        case .photos: return "photo.on.rectangle"
        case .backup: return "externaldrive.badge.checkmark"
        case .connection: return "network"
        }
    }

    var label: some View { Label(rawValue, systemImage: icon) }
}

private enum WorkspaceRoute: Hashable {
    case destination(Destination)
    case folder(FfiDirectoryEntry)
    case file(FfiDirectoryEntry)
}

struct WorkspaceView: View {
    let model: WorkspaceModel
    @State private var destination: Destination? = .files
    @State private var folders: [FfiDirectoryEntry] = []
    @State private var inspected: FfiDirectoryEntry?
    @State private var path: [WorkspaceRoute] = []

    var body: some View {
        Group {
            if UIDevice.current.userInterfaceIdiom == .pad {
                split
            } else {
                stack
            }
        }
        .onChange(of: model.account?.id) { previous, _ in
            guard previous != nil else { return }
            folders = []
            inspected = nil
            if path.last == .destination(.connection) { path = [.destination(.connection)] }
        }
        .alert("OpenNAS", isPresented: Binding(
            get: { model.message != nil },
            set: { if !$0 { model.message = nil } }
        )) {
            Button("OK") { model.message = nil }
        } message: {
            Text(model.message ?? "")
        }
    }

    private var split: some View {
        NavigationSplitView {
            List(selection: $destination) {
                Section("Library") {
                    Destination.files.label.tag(Destination.files)
                    Destination.photos.label.tag(Destination.photos)
                        .badge(Int(clamping: model.status?.snapshot.notBackedUp ?? 0))
                }
                Section("Manage NAS") {
                    Destination.backup.label.tag(Destination.backup)
                    Destination.connection.label.tag(Destination.connection)
                }
            }
            .navigationTitle("OpenNAS")
        } content: {
            switch destination {
            case .files:
                folderList(folders.last) { entry in
                    if entry.directory {
                        folders.append(entry)
                        inspected = nil
                    } else {
                        inspected = entry
                    }
                }
                .toolbar {
                    if !folders.isEmpty {
                        Menu {
                            Button("Root") { folders = []; inspected = nil }
                            ForEach(Array(folders.enumerated()), id: \.offset) { index, folder in
                                Button(folder.name) {
                                    folders = Array(folders.prefix(index + 1))
                                    inspected = nil
                                }
                            }
                        } label: {
                            Label("Folder path", systemImage: "point.3.connected.trianglepath.dotted")
                        }
                        .accessibilityLabel("Folder path")
                    }
                }
            case .photos: PhotosBackupView(model: model)
            case .backup: VerifiedBackupsView(model: model).id(model.account?.id)
            case .connection: ConnectionView(model: model)
            case nil: ContentUnavailableView("Select a destination", systemImage: "sidebar.left")
            }
        } detail: {
            if destination == .files, let inspected {
                FileInspector(file: inspected, engine: model.engine) { destination = .backup }
                    .id(inspected.href)
            } else {
                ContentUnavailableView("File inspector", systemImage: "doc")
            }
        }
    }

    private var stack: some View {
        NavigationStack(path: $path) {
            List {
                Section("Library") {
                    link(.files)
                    link(.photos)
                        .badge(Int(clamping: model.status?.snapshot.notBackedUp ?? 0))
                }
                Section("Manage NAS") {
                    link(.backup)
                    link(.connection)
                }
            }
            .navigationTitle("OpenNAS")
            .navigationDestination(for: WorkspaceRoute.self) { route in
                switch route {
                case .destination(.files):
                    folderList(nil, open: openInStack)
                case .destination(.photos):
                    PhotosBackupView(model: model)
                case .destination(.backup):
                    VerifiedBackupsView(model: model).id(model.account?.id)
                case .destination(.connection):
                    ConnectionView(model: model)
                case .folder(let folder):
                    folderList(folder, open: openInStack)
                case .file(let file):
                    FileInspector(file: file, engine: model.engine) { path = [.destination(.backup)] }
                }
            }
        }
    }

    private func link(_ destination: Destination) -> some View {
        NavigationLink(value: WorkspaceRoute.destination(destination)) { destination.label }
    }

    private func openInStack(_ entry: FfiDirectoryEntry) {
        path.append(entry.directory ? .folder(entry) : .file(entry))
    }

    private func folderList(_ folder: FfiDirectoryEntry?, open: @escaping (FfiDirectoryEntry) -> Void) -> some View {
        Group {
            if let engine = model.engine {
                FolderList(engine: engine, folder: folder, open: open)
            } else {
                ContentUnavailableView {
                    Label("Connect your NAS", systemImage: "network")
                } actions: {
                    Button("Connection") {
                        if UIDevice.current.userInterfaceIdiom == .pad { destination = .connection }
                        else { path.append(.destination(.connection)) }
                    }
                    .buttonStyle(.borderedProminent)
                }
            }
        }
        .navigationTitle(folder?.name ?? "Files")
    }
}

private struct FolderList: View {
    let engine: MobileEngine
    let folder: FfiDirectoryEntry?
    let open: (FfiDirectoryEntry) -> Void

    @State private var listing: FfiDirectoryListing?
    @State private var search = ""
    @State private var loadFailed = false
    @State private var queryID = UUID()

    private var entries: [FfiDirectoryEntry] {
        let entries = listing?.entries ?? []
        return search.isEmpty ? entries : entries.filter { $0.name.localizedCaseInsensitiveContains(search) }
    }

    var body: some View {
        List {
            if let listing, listing.truncated {
                Label("This folder is too big to list in full. Showing \(listing.entries.count.formatted()) of its items. Other files, and possibly folders, are missing.", systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.secondary)
            }
            if let listing, listing.skippedInvalid > 0 {
                Label("Items with names OpenNAS can’t use aren’t shown", systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.secondary)
            }
            ForEach(entries, id: \.href) { entry in
                Button { open(entry) } label: {
                    HStack {
                        Label(entry.name, systemImage: entry.directory ? "folder" : "doc")
                            .frame(maxWidth: .infinity, alignment: .leading)
                        if let bytes = entry.bytes, !entry.directory {
                            Text(fileSize(bytes)).foregroundStyle(.secondary)
                        }
                        Image(systemName: "chevron.forward")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .accessibilityHidden(true)
                    }
                    .frame(minHeight: 44)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityHint(entry.directory ? "Opens folder" : "Opens inspector")
            }
        }
        .overlay {
            if entries.isEmpty {
                if loadFailed {
                    ContentUnavailableView {
                        Label("Couldn’t open this folder", systemImage: "exclamationmark.triangle")
                    } actions: {
                        Button("Retry") { queryID = UUID() }
                    }
                } else if listing == nil {
                    ProgressView("Loading folder")
                } else if search.isEmpty {
                    ContentUnavailableView("Empty folder", systemImage: "folder")
                } else {
                    ContentUnavailableView.search(text: search)
                }
            }
        }
        .searchable(text: $search, prompt: "Search this folder")
        .task(id: LoadKey(folder: folder?.href, request: queryID, engine: ObjectIdentifier(engine))) {
            await load()
        }
        .refreshable { await load() }
    }

    private struct LoadKey: Equatable {
        let folder: String?
        let request: UUID
        let engine: ObjectIdentifier
    }

    @MainActor
    private func load() async {
        loadFailed = false
        listing = nil
        do {
            let result = try await engine.browse(href: folder?.href)
            try Task.checkCancellation()
            listing = result
        } catch {
            if !Task.isCancelled { loadFailed = true }
        }
    }
}

private struct FileInspector: View {
    let file: FfiDirectoryEntry
    let engine: MobileEngine?
    let findBackups: () -> Void

    @State private var download: Task<Void, Never>?
    @State private var opened: URL?
    @State private var saving: URL?
    @State private var choosingPlace = false
    @State private var note: String?

    var body: some View {
        List {
            Section {
                LabeledContent("Path", value: file.path)
                if let bytes = file.bytes { LabeledContent("Size", value: fileSize(bytes)) }
                if let modified = file.modifiedAt {
                    LabeledContent("Modified", value: Date(timeIntervalSince1970: Double(modified)).formatted())
                }
            }
            Section {
                if download != nil {
                    ProgressView("Downloading")
                    Button("Cancel", systemImage: "xmark", role: .cancel) { download?.cancel() }
                } else {
                    Button("Open", systemImage: "eye") { start { opened = $0 } }
                    Button("Save a copy", systemImage: "square.and.arrow.down") {
                        start { saving = $0; choosingPlace = true }
                    }
                    Button("Find verified backups", systemImage: "magnifyingglass", action: findBackups)
                }
            } footer: {
                if let note { Text(note) }
            }
            .disabled(engine == nil)
        }
        .navigationTitle(file.name)
        .quickLookPreview($opened)
        .fileMover(isPresented: $choosingPlace, file: saving) { result in
            if case .success = result { note = "Saved a copy." } else { note = "The copy could not be saved." }
            saving = nil
        }
        .onDisappear { download?.cancel() }
    }

    private func start(_ show: @escaping @MainActor (URL) -> Void) {
        guard download == nil, let engine else { return }
        note = nil
        download = Task { @MainActor in
            defer { download = nil }
            let cancellation = DownloadCancellation()
            do {
                // Only the most recently opened file stays on the device.
                OpenedFiles.clear()
                let folder = try OpenedFiles.newFolder()
                let path = try await withTaskCancellationHandler {
                    try await engine.downloadFile(href: file.href, destDir: folder.path, cancellation: cancellation)
                } onCancel: {
                    cancellation.cancel()
                }
                try Task.checkCancellation()
                show(URL(fileURLWithPath: path))
            } catch {
                if !Task.isCancelled { note = OpenedFiles.message(error) }
            }
        }
    }
}

private struct ConnectionView: View {
    let model: WorkspaceModel
    @State private var address = ""
    @State private var username = ""
    @State private var password = ""
    @State private var inspection: PairingInspection?
    @State private var confirming = false
    @State private var progress: String?
    @State private var deviceName = UIDevice.current.model

    private var linked: NASDestination? { model.destination.flatMap { $0.pinnedSHA256 == nil ? nil : $0 } }
    private var manual: NASDestination? { model.destination.flatMap { $0.pinnedSHA256 == nil ? $0 : nil } }

    var body: some View {
        Form {
            Section {
                if let linked {
                    LabeledContent("Linked NAS", value: linked.endpoint.host() ?? linked.endpoint.absoluteString)
                }
                if let progress {
                    ProgressView(progress)
                } else {
                    PasteButton(payloadType: String.self) { links in
                        Task { @MainActor in await inspect(links.first ?? "") }
                    }
                    .disabled(model.working)
                }
            } header: {
                Text("OpenNAS companion")
            } footer: {
                Text("On your NAS, open the companion and choose Link device. Copy the link, then paste it here.")
            }
            Section("Other WebDAV") {
                if let manual {
                    LabeledContent("WebDAV collection", value: manual.endpoint.absoluteString)
                } else {
                    TextField("HTTPS WebDAV collection", text: $address)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityLabel("HTTPS WebDAV collection")
                }
                TextField("Username", text: $username)
                    .textContentType(.username)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                SecureField("Password", text: $password)
                    .textContentType(.password)
                Button(manual == nil ? "Connect" : "Update credentials") {
                    Task {
                        let endpoint = manual?.endpoint.absoluteString ?? address
                        if await model.connect(address: endpoint, username: username, password: password) {
                            password = ""
                            username = ""
                        }
                    }
                }
                .disabled(model.working || username.isEmpty || password.isEmpty || (manual == nil && address.isEmpty))
            }
        }
        .navigationTitle("Connection")
        .alert("Link this NAS?", isPresented: $confirming, presenting: inspection) { inspection in
            if inspection.summary().updateMessage == nil {
                TextField("Name for this device", text: $deviceName)
                Button("Link") {
                    Task { @MainActor in
                        progress = "Linking NAS"
                        defer { progress = nil }
                        _ = await model.link(inspection, deviceName: deviceName)
                    }
                }
            }
            Button("Cancel", role: .cancel) {}
        } message: { inspection in
            let nas = inspection.summary()
            Text(nas.updateMessage
                ?? "\u{2068}\(nas.name)\u{2069} at \(nas.host). Certificate begins \(nas.fingerprintPrefix).")
        }
        .onDisappear { password = "" }
    }

    @MainActor
    private func inspect(_ link: String) async {
        progress = "Checking link"
        defer { progress = nil }
        do {
            inspection = try await inspectPairingLink(link: link)
            confirming = true
        } catch FfiError.Operation(kind: _, message: let reason) {
            model.message = reason
        } catch {
            model.message = WorkspaceModel.safeMessage(error)
        }
    }
}

private struct PhotosBackupView: View {
    let model: WorkspaceModel
    @Environment(\.openURL) private var openURL

    var body: some View {
        List {
            Section("Photo library") {
                LabeledContent("Access", value: permissionLabel)
                switch model.permission {
                case .notDetermined:
                    Button("Allow Photos access") { Task { await model.requestPhotosAccess() } }
                case .denied, .limited:
                    Button("Open Photos settings", systemImage: "gear") {
                        if let url = URL(string: UIApplication.openSettingsURLString) { openURL(url) }
                    }
                default: EmptyView()
                }
                if !model.canBackUpPhotos {
                    Text("Photo backup isn’t available with a linked NAS yet. iOS uploads photos in the background and can’t check the companion’s certificate.")
                        .foregroundStyle(.secondary)
                }
                if model.unreadable > 0 {
                    LabeledContent("Resources that couldn’t be scanned", value: model.unreadable.formatted())
                }
            }
            Section("Backup activity") {
                if let status = model.status {
                    if let failure = status.failureMessage {
                        Label(failure, systemImage: "exclamationmark.triangle")
                    }
                    ForEach(BackupStatus.State.allCases) { state in
                        let count = state == .verified ? status.backedUp : status.count(state)
                        LabeledContent(state.label, value: count.formatted())
                            .monospacedDigit()
                    }
                    if let pause = status.pauseMessage {
                        Label(pause, systemImage: "pause.circle")
                    }
                } else {
                    Label("Connect your NAS", systemImage: "network")
                }
                if model.working { ProgressView("Working") }
                Button(model.queueEnabled ? "Scan library" : "Run backup", systemImage: "play") { model.run() }
                    .disabled(model.working || !model.canReadPhotos || !model.canBackUpPhotos || model.engine == nil)
                if model.queueEnabled {
                    Button("Pause backup queue", systemImage: "pause") { model.pause() }
                }
            }
        }
        .navigationTitle("Photos backup")
        .refreshable { await model.activate() }
    }

    private var permissionLabel: String {
        switch model.permission {
        case .authorized: return "Full library"
        case .limited: return "Selected photos"
        case .notDetermined: return "Permission required"
        case .denied: return "Denied"
        case .restricted: return "Restricted"
        @unknown default: return "Unavailable"
        }
    }
}

private struct VerifiedBackupsView: View {
    let model: WorkspaceModel
    @State private var items: [FfiWorkspaceItem] = []
    @State private var offset: UInt32 = 0
    @State private var restoring: String?
    @State private var restored: String?

    var body: some View {
        List {
            if items.isEmpty {
                ContentUnavailableView("No verified backups", systemImage: "externaldrive.badge.checkmark")
            }
            ForEach(items, id: \.id) { item in
                VStack(alignment: .leading, spacing: 6) {
                    Text(item.path)
                    Text(fileSize(item.bytes)).foregroundStyle(.secondary)
                    if let date = item.verifiedAt {
                        LabeledContent("Verified", value: Date(timeIntervalSince1970: Double(date)).formatted())
                            .font(.subheadline)
                    }
                    if let resource = metadata(for: item), PhotoRestore.canImport(resource) {
                        if restoring == item.id { ProgressView("Restoring") }
                        else if restored == item.id { Label("Restored to Photos", systemImage: "checkmark") }
                        else {
                            Button("Restore to Photos", systemImage: "square.and.arrow.down") {
                                Task { await restore(item, resource: resource) }
                            }
                            .disabled(restoring != nil)
                            .accessibilityHint(item.path)
                        }
                    }
                }
            }
            if offset > 0 { Button("Previous") { offset -= 100 } }
            if items.count == 100 { Button("Next") { offset += 100 } }
        }
        .navigationTitle("Backup & Restore")
        .task(id: RefreshKey(offset: offset, engine: model.engine.map(ObjectIdentifier.init))) { await load() }
        .refreshable { await load() }
    }

    private struct RefreshKey: Equatable {
        let offset: UInt32
        let engine: ObjectIdentifier?
    }

    private func load() async {
        guard let engine = model.engine else { items = []; return }
        do {
            let requestedOffset = offset
            let result = try await engine.verifiedItems(offset: requestedOffset)
            try Task.checkCancellation()
            if offset == requestedOffset { items = result }
        } catch {
            if !Task.isCancelled { model.message = WorkspaceModel.safeMessage(error) }
        }
    }

    private func metadata(for item: FfiWorkspaceItem) -> PhotoResource? {
        guard let account = model.account,
              let storage = try? SharedStorage().forAccount(account.id) else { return nil }
        return try? PhotoResource.decodeLocator(item, legacyStorage: storage)
    }

    private func restore(_ item: FfiWorkspaceItem, resource: PhotoResource) async {
        guard let engine = model.engine, restoring == nil else { return }
        restoring = item.id
        defer { restoring = nil }
        do {
            try await PhotoRestore.restore(item, resource: resource, engine: engine)
            restored = item.id
        } catch {
            model.message = WorkspaceModel.safeMessage(error)
        }
    }
}

private func fileSize(_ count: UInt64) -> String {
    ByteCountFormatter.string(fromByteCount: Int64(clamping: count), countStyle: .file)
}
