import SopranoKit
import SwiftUI
import VisionKit

/// Shown while this phone is not paired: scan Soprano's QR code, or paste its pairing link.
struct PairView: View {
    @Environment(AppModel.self) private var model
    @Environment(Toasts.self) private var toasts
    @Environment(\.palette) private var palette
    @State private var link = ""
    @State private var error: String?
    @State private var pairing = false
    @State private var scanning = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                VStack(alignment: .leading, spacing: 12) {
                    Image("Logo")
                        .resizable()
                        .frame(width: 72, height: 72)
                        .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
                    Text("Pair with Soprano").font(.largeTitle.bold())
                    Text("Follow and answer your coding agents from this iPhone. Soprano is only reachable over your tailnet.")
                        .foregroundStyle(palette.muted)
                }

                if let notice = model.pairNotice {
                    Label(notice, systemImage: "exclamationmark.triangle")
                        .font(.subheadline)
                        .foregroundStyle(palette.approval)
                        .padding(12)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(palette.approval.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
                }

                VStack(alignment: .leading, spacing: 10) {
                    step(1, "On the computer, open **Soprano ▸ Settings ▸ Mobile**.")
                    step(2, "Scan its QR code here, in the app. The iPhone's Camera app would open the code in Safari instead.")
                    step(3, "Or copy the pairing link there and paste it below.")
                }

                Button {
                    scanning = true
                } label: {
                    Label("Scan QR code", systemImage: "qrcode.viewfinder")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(SolidButtonStyle())
                .disabled(pairing)

                VStack(alignment: .leading, spacing: 8) {
                    Text("Pairing link").font(.subheadline.weight(.medium)).foregroundStyle(palette.muted)
                    HStack(spacing: 8) {
                        TextField("https://…/pair#t=…", text: $link)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .keyboardType(.URL)
                            .submitLabel(.go)
                            .onSubmit { pair(link) }
                            .fieldStyle()
                        PasteButton(payloadType: String.self) { strings in
                            guard let text = strings.first else { return }
                            Task { @MainActor in
                                link = text
                                pair(text)
                            }
                        }
                        .labelStyle(.iconOnly)
                        .buttonBorderShape(.roundedRectangle(radius: 10))
                        .tint(palette.raised)
                    }
                    if let error {
                        Text(error).font(.footnote).foregroundStyle(palette.failed)
                    }
                    Button {
                        pair(link)
                    } label: {
                        HStack {
                            if pairing { ProgressView().controlSize(.small) }
                            Text(pairing ? "Pairing…" : "Pair")
                        }
                        .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(QuietButtonStyle())
                    .disabled(pairing || link.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
            .padding(24)
            .frame(maxWidth: 560)
            .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .background(palette.background.ignoresSafeArea())
        .foregroundStyle(palette.foreground)
        .sheet(isPresented: $scanning) {
            ScanSheet { code in
                scanning = false
                link = code
                pair(code)
            }
        }
    }

    private func step(_ number: Int, _ text: LocalizedStringKey) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text("\(number)")
                .font(.footnote.weight(.semibold))
                .foregroundStyle(palette.solidForeground)
                .frame(width: 22, height: 22)
                .background(palette.solid, in: Circle())
            Text(text).foregroundStyle(palette.foreground)
        }
    }

    private func pair(_ text: String) {
        guard let parsed = PairLink(text) else {
            error = "That does not look like a pairing link. Copy it from Settings ▸ Mobile in Soprano."
            return
        }
        error = nil
        pairing = true
        Task {
            do {
                try await model.pair(parsed, deviceName: Device.name)
                toasts.show("Paired with Soprano")
            } catch {
                self.error = error.localizedDescription
            }
            pairing = false
        }
    }
}

/// The camera, looking for a pairing QR code.
struct ScanSheet: View {
    let onCode: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var rejected: String?

    var body: some View {
        NavigationStack {
            Group {
                if DataScannerViewController.isSupported && DataScannerViewController.isAvailable {
                    QRScanner { payload in
                        if PairLink(payload) != nil {
                            onCode(payload)
                        } else {
                            rejected = "That QR code is not a Soprano pairing code."
                        }
                    }
                    .ignoresSafeArea()
                    .overlay(alignment: .bottom) {
                        Text(rejected ?? "Point the camera at the QR code in Settings ▸ Mobile.")
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 16)
                            .padding(.vertical, 10)
                            .background(.black.opacity(0.6), in: Capsule())
                            .padding(.bottom, 32)
                    }
                } else {
                    Placeholder(
                        systemImage: "camera",
                        message: DataScannerViewController.isSupported
                            ? "Soprano may not use the camera. Allow it in Settings ▸ Soprano, or paste the pairing link instead."
                            : "This device has no camera to scan with. Paste the pairing link instead."
                    ) {
                        if DataScannerViewController.isSupported {
                            Button("Open Settings") {
                                if let url = URL(string: UIApplication.openSettingsURLString) {
                                    UIApplication.shared.open(url)
                                }
                            }
                            .buttonStyle(QuietButtonStyle())
                        }
                    }
                    .frame(maxHeight: .infinity)
                    .background(palette.background)
                }
            }
            .navigationTitle("Scan pairing code")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
        }
    }
}

/// VisionKit's live scanner for QR codes; reports each code it reads.
struct QRScanner: UIViewControllerRepresentable {
    let onPayload: (String) -> Void

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])],
            qualityLevel: .balanced,
            recognizesMultipleItems: false,
            isHighFrameRateTrackingEnabled: false,
            isHighlightingEnabled: true)
        scanner.delegate = context.coordinator
        try? scanner.startScanning()
        return scanner
    }

    func updateUIViewController(_ scanner: DataScannerViewController, context: Context) {
        context.coordinator.onPayload = onPayload
    }

    static func dismantleUIViewController(_ scanner: DataScannerViewController, coordinator: Coordinator) {
        scanner.stopScanning()
    }

    func makeCoordinator() -> Coordinator {
        Coordinator(onPayload: onPayload)
    }

    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        var onPayload: (String) -> Void
        private var last: String?

        init(onPayload: @escaping (String) -> Void) {
            self.onPayload = onPayload
        }

        func dataScanner(_ dataScanner: DataScannerViewController, didAdd addedItems: [RecognizedItem], allItems: [RecognizedItem]) {
            for item in addedItems {
                guard case .barcode(let barcode) = item, let payload = barcode.payloadStringValue, payload != last else { continue }
                last = payload
                onPayload(payload)
            }
        }
    }
}
