$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
# OLE asks the data object for pixels when the foreground application reads them.
Add-Type -ReferencedAssemblies System.Windows.Forms,System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
using System.IO;
using System.Windows.Forms;
public sealed class OutpostClipboardImage : IDataObject {
    readonly DataObject data = new DataObject();
    public bool Read { get; private set; }
    public OutpostClipboardImage(Bitmap bitmap, MemoryStream png) {
        data.SetData(DataFormats.Bitmap, true, bitmap);
        data.SetData("PNG", false, png);
    }
    public object GetData(string format, bool convert) {
        object value = data.GetData(format, convert);
        if (value != null) Read = true;
        return value;
    }
    public object GetData(string format) { return GetData(format, true); }
    public object GetData(Type type) { return GetData(type.FullName); }
    public bool GetDataPresent(string format, bool convert) { return data.GetDataPresent(format, convert); }
    public bool GetDataPresent(string format) { return data.GetDataPresent(format); }
    public bool GetDataPresent(Type type) { return data.GetDataPresent(type); }
    public string[] GetFormats(bool convert) { return data.GetFormats(convert); }
    public string[] GetFormats() { return data.GetFormats(); }
    public void SetData(string format, bool convert, object value) { throw new NotSupportedException(); }
    public void SetData(string format, object value) { throw new NotSupportedException(); }
    public void SetData(Type type, object value) { throw new NotSupportedException(); }
    public void SetData(object value) { throw new NotSupportedException(); }
    [System.Runtime.InteropServices.DllImport("ole32.dll")]
    public static extern int OleFlushClipboard();
}
'@
$png = New-Object IO.MemoryStream
[Console]::OpenStandardInput().CopyTo($png)
$png.Position = 0
$bitmap = [Drawing.Bitmap]::FromStream($png)
try {
    $png.Position = 0
    $image = [OutpostClipboardImage]::new($bitmap, $png)
    [Windows.Forms.Clipboard]::SetDataObject($image, $false, 8, 50)
    [Console]::WriteLine('offered')
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while (!$image.Read -and $timer.ElapsedMilliseconds -lt 8000) {
        [Windows.Forms.Application]::DoEvents()
        [Threading.Thread]::Sleep(15)
    }
    $read = $image.Read
    # OLE flushes this process's offer only while it still owns the clipboard.
    [void][OutpostClipboardImage]::OleFlushClipboard()
    if ($read) { [Console]::WriteLine('read') }
} finally {
    $bitmap.Dispose()
    $png.Dispose()
}
