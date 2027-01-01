using System;
using System.Formats.Asn1;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Cryptography.Pkcs;
using System.Security.Cryptography.X509Certificates;

// Compiled by PowerShell 7 on the isolated signing runner. SignTool /pa binds
// the file to the embedded signature. SIP supplies the CMS for policy checks.
public static class EmbeddedSignature
{
    const string Sha256 = "2.16.840.1.101.3.4.2.1";
    const string Timestamp = "1.3.6.1.4.1.311.3.3.1";
    const string Nested = "1.3.6.1.4.1.311.2.4.1";

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Subject {
        public uint Size;
        public IntPtr SubjectType, File;
        public string Path, Display;
        public uint Reserved, Version;
        public IntPtr Provider, Algorithm;
        public uint ParameterSize;
        public IntPtr Parameters;
        public uint Flags, Encoding, Reserved2, Capi, Security, Index, Choice;
        public IntPtr Union, Client;
    }

    [DllImport("crypt32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    static extern bool CryptSIPRetrieveSubjectGuid(string path, IntPtr file, out Guid guid);

    [DllImport("crypt32.dll", ExactSpelling = true)]
    static extern bool CryptSIPGetSignedDataMsg(ref Subject subject, out uint encoding,
        uint index, ref uint size, [Out] byte[] data);

    static void Require(bool ok) {
        if (!ok) throw new CryptographicException();
    }

    static byte[] ReadSignature(string path, bool msi) {
        Require(CryptSIPRetrieveSubjectGuid(path, IntPtr.Zero, out Guid guid));
        Require(guid == new Guid(msi ? "000c10f1-0000-0000-c000-000000000046"
                                    : "c689aab8-8e78-11d0-8c47-00c04fc295ee"));
        var subject = new Subject {
            Size = (uint)Marshal.SizeOf<Subject>(), Path = path,
            SubjectType = Marshal.AllocHGlobal(16)
        };
        try {
            Marshal.StructureToPtr(guid, subject.SubjectType, false);
            uint length = 0;
            Require(CryptSIPGetSignedDataMsg(ref subject, out _, 0, ref length, null));
            Require(length > 0 && length <= 16 * 1024 * 1024);
            var bytes = new byte[length];
            Require(CryptSIPGetSignedDataMsg(ref subject, out _, 0, ref length, bytes));
            return bytes;
        } finally { Marshal.FreeHGlobal(subject.SubjectType); }
    }

    // A second WIN_CERTIFICATE can carry a second independent primary signature.
    static void SingleCertificate(string path) {
        using var input = new BinaryReader(File.OpenRead(path));
        input.BaseStream.Position = 60;
        long optional = input.ReadUInt32() + 24L;
        input.BaseStream.Position = optional;
        var magic = input.ReadUInt16();
        Require(magic == 0x20b || magic == 0x10b);
        input.BaseStream.Position = optional + (magic == 0x20b ? 112 : 96) + 32;
        long offset = input.ReadUInt32();
        long size = input.ReadUInt32();
        Require(size >= 8 && offset + size <= input.BaseStream.Length);
        input.BaseStream.Position = offset;
        Require(((input.ReadUInt32() + 7L) & ~7L) == size);
        Require(input.ReadUInt16() == 0x200 && input.ReadUInt16() == 2);
    }

    static bool HasEvPolicy(X509Certificate2 leaf) {
        var policies = new AsnReader(leaf.Extensions["2.5.29.32"].RawData, AsnEncodingRules.DER).ReadSequence();
        while (policies.HasData)
            if (policies.ReadSequence().ReadObjectIdentifier() == "2.23.140.1.3") return true;
        return false;
    }

    static void Trust(X509Certificate2 cert, SignedCms cms, string usage, DateTime time) {
        using var chain = new X509Chain();
        chain.ChainPolicy.RevocationMode = X509RevocationMode.Online;
        chain.ChainPolicy.RevocationFlag = X509RevocationFlag.ExcludeRoot;
        chain.ChainPolicy.ExtraStore.AddRange(cms.Certificates);
        chain.ChainPolicy.ApplicationPolicy.Add(new Oid(usage));
        chain.ChainPolicy.VerificationTime = time;
        Require(chain.Build(cert));
    }

    public static string Inspect(string path, string role) {
        if (role != "msi") SingleCertificate(path);
        var cms = new SignedCms();
        cms.Decode(ReadSignature(path, role == "msi"));
        Require(cms.SignerInfos.Count == 1 && cms.ContentInfo.ContentType.Value == "1.3.6.1.4.1.311.2.1.4");
        var signer = cms.SignerInfos[0];
        Require(signer.DigestAlgorithm.Value == Sha256);
        // SpcIndirectDataContent contains the file digest in its second sequence.
        var data = new AsnReader(cms.ContentInfo.Content, AsnEncodingRules.BER);
        var first = data.ReadSequence();
        if (!data.HasData) { data = first; data.ReadSequence(); }
        var digest = data.ReadSequence();
        data.ThrowIfNotEmpty();
        Require(digest.ReadSequence().ReadObjectIdentifier() == Sha256 && digest.ReadOctetString().Length == 32);
        digest.ThrowIfNotEmpty();

        const string codeSigning = "1.3.6.1.5.5.7.3.3";
        var leaf = signer.Certificate;
        Require(HasEvPolicy(leaf));
        var eku = (X509EnhancedKeyUsageExtension)leaf.Extensions["2.5.29.37"];
        Require(eku.EnhancedKeyUsages.Cast<Oid>().Any(o => o.Value == codeSigning));
        var attrs = signer.UnsignedAttributes.Cast<CryptographicAttributeObject>().ToArray();
        Require(!attrs.Any(a => a.Oid.Value == Nested));
        var stamp = attrs.Single(a => a.Oid.Value == Timestamp);
        Require(stamp.Values.Count == 1);
        byte[] raw = stamp.Values[0].RawData;
        Require(Rfc3161TimestampToken.TryDecode(raw, out var token, out int consumed) && consumed == raw.Length);
        Require(token.TokenInfo.HashAlgorithmId.Value == Sha256);
        Require(token.VerifySignatureForSignerInfo(signer, out var tsa, cms.Certificates));
        var at = token.TokenInfo.Timestamp.UtcDateTime;
        Require(at <= DateTime.UtcNow);
        Trust(tsa, token.AsSignedCms(), "1.3.6.1.5.5.7.3.8", at);
        Trust(leaf, cms, codeSigning, at);
        return leaf.GetCertHashString(HashAlgorithmName.SHA256);
    }
}
