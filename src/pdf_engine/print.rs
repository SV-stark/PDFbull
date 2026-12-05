use super::*;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrintJobOptions {
    pub copies: Option<u16>,
    pub duplex: Option<String>,
    pub orientation: Option<String>,
    pub media_size: Option<String>,
}

impl PrintJobOptions {
    fn is_default(&self) -> bool {
        self.copies.is_none()
            && self.duplex.is_none()
            && self.orientation.is_none()
            && self.media_size.is_none()
    }

    #[cfg(windows)]
    fn to_print_ticket_xml(&self) -> String {
        if self.is_default() {
            return String::new();
        }
        let mut body = String::new();
        if let Some(copies) = self.copies {
            let n = copies.max(1);
            body.push_str(&format!(
                "<psf:ParameterInit name=\"psk:JobCopiesAllDocuments\">\
                 <psf:Value xsi:type=\"xsd:integer\">{n}</psf:Value>\
                 </psf:ParameterInit>"
            ));
        }
        if let Some(ref duplex) = self.duplex {
            body.push_str(&format!(
                "<psf:Feature name=\"psk:JobDuplexAllDocumentsContiguously\">\
                 <psf:Option name=\"psk:{duplex}\" />\
                 </psf:Feature>"
            ));
        }
        if let Some(ref orient) = self.orientation {
            body.push_str(&format!(
                "<psf:Feature name=\"psk:PageOrientation\">\
                 <psf:Option name=\"psk:{orient}\" />\
                 </psf:Feature>"
            ));
        }
        if let Some(ref media) = self.media_size {
            body.push_str(&format!(
                "<psf:Feature name=\"psk:PageMediaSize\">\
                 <psf:Option name=\"psk:{media}\" />\
                 </psf:Feature>"
            ));
        }
        format!(
            "<psf:PrintTicket \
             xmlns:psf=\"http://schemas.microsoft.com/windows/2003/08/printing/printschemaframework\" \
             xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" \
             xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" \
             version=\"1\" \
             xmlns:psk=\"http://schemas.microsoft.com/windows/2003/08/printing/printschemakeywords\">\
             {body}</psf:PrintTicket>"
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrinterCapabilitiesInfo {
    pub printer_name: String,
    pub max_copies: u16,
    pub duplex_options: Vec<String>,
    pub media_sizes: Vec<String>,
    pub orientations: Vec<String>,
}

#[cfg(windows)]
fn resolve_printer_device(
    printer_name: Option<&str>,
) -> PdfResult<winprint::printer::PrinterDevice> {
    use winprint::printer::PrinterDevice;
    if let Some(name) = printer_name {
        PrinterDevice::all()
            .map_err(|e| PdfError::IoError(format!("Failed to list printers: {e}")))?
            .into_iter()
            .find(|d| d.name() == name)
            .ok_or_else(|| PdfError::IoError(format!("Printer '{name}' not found")))
    } else {
        match PrinterDevice::user_default() {
            Ok(Some(default_dev)) => Ok(default_dev),
            _ => PrinterDevice::all()
                .map_err(|e| PdfError::IoError(format!("Failed to list printers: {e}")))?
                .into_iter()
                .next()
                .ok_or_else(|| PdfError::IoError("No printers found".into())),
        }
    }
}

impl DocumentStore {
    #[cfg(windows)]
    pub fn print_document(path: &str, printer_name: Option<&str>) -> PdfResult<()> {
        Self::print_document_with_options(path, printer_name, &PrintJobOptions::default())
    }

    #[cfg(windows)]
    pub fn print_document_with_options(
        path: &str,
        printer_name: Option<&str>,
        opts: &PrintJobOptions,
    ) -> PdfResult<()> {
        use winprint::printer::{FilePrinter, WinPdfPrinter};
        use winprint::ticket::{PrintTicket, PrintTicketBuilder};

        let device = resolve_printer_device(printer_name)?;
        let ticket = if opts.is_default() {
            PrintTicket::default()
        } else {
            let mut builder = PrintTicketBuilder::new(&device)
                .map_err(|e| PdfError::IoError(format!("PrintTicketBuilder init failed: {e}")))?;
            let delta = opts.to_print_ticket_xml();
            if !delta.is_empty() {
                builder
                    .merge(PrintTicket::from_xml(delta))
                    .map_err(|e| PdfError::IoError(format!("Invalid print options: {e}")))?;
            }
            builder
                .build()
                .map_err(|e| PdfError::IoError(format!("PrintTicket build failed: {e}")))?
        };

        let printer = WinPdfPrinter::new(device);
        printer
            .print(std::path::Path::new(path), ticket)
            .map_err(|e| PdfError::IoError(format!("Print failed: {e}")))?;
        Ok(())
    }

    #[cfg(windows)]
    pub fn get_printer_capabilities(
        printer_name: Option<&str>,
    ) -> PdfResult<PrinterCapabilitiesInfo> {
        use winprint::ticket::PrintCapabilities;

        let device = resolve_printer_device(printer_name)?;
        let caps = PrintCapabilities::fetch(&device)
            .map_err(|e| PdfError::IoError(format!("Failed to query print capabilities: {e}")))?;
        Ok(PrinterCapabilitiesInfo {
            printer_name: device.name().to_string(),
            max_copies: caps.max_copies().map(|c| c.0).unwrap_or(99),
            duplex_options: caps.duplexes().map(|d| format!("{d:?}")).collect(),
            media_sizes: caps.page_media_sizes().map(|m| format!("{m:?}")).collect(),
            orientations: caps.page_orientations().map(|o| format!("{o:?}")).collect(),
        })
    }

    #[cfg(not(windows))]
    pub fn print_document(_path: &str, _printer_name: Option<&str>) -> PdfResult<()> {
        Err(PdfError::IoError(
            "Printing is only supported on Windows".into(),
        ))
    }

    #[cfg(not(windows))]
    pub fn print_document_with_options(
        _path: &str,
        _printer_name: Option<&str>,
        _opts: &PrintJobOptions,
    ) -> PdfResult<()> {
        Err(PdfError::IoError(
            "Printing is only supported on Windows".into(),
        ))
    }

    #[cfg(not(windows))]
    pub fn get_printer_capabilities(
        _printer_name: Option<&str>,
    ) -> PdfResult<PrinterCapabilitiesInfo> {
        Err(PdfError::IoError(
            "Printing is only supported on Windows".into(),
        ))
    }

    /// Returns a sorted list of all available printer names on this system.
    #[cfg(windows)]
    pub fn list_printers() -> PdfResult<Vec<String>> {
        use winprint::printer::PrinterDevice;
        PrinterDevice::all()
            .map(|devices| {
                let mut names: Vec<String> =
                    devices.into_iter().map(|d| d.name().to_string()).collect();
                names.sort_unstable();
                names
            })
            .map_err(|e| PdfError::IoError(format!("Failed to list printers: {e}")))
    }

    #[cfg(not(windows))]
    pub fn list_printers() -> PdfResult<Vec<String>> {
        Ok(Vec::new())
    }
}
