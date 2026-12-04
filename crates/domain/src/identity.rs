//! A subnet's self-declared identity.

use crate::NetUid;

/// One subnet's identity, from `SubnetIdentitiesV3`. Each text field is `None` when the chain
/// holds no text for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubnetIdentity {
    /// The subnet.
    pub netuid: NetUid,
    /// The chain's `subnet_name`.
    pub name: Option<String>,
    /// The repository link.
    pub github_repo: Option<String>,
    /// The chain's `subnet_contact`.
    pub contact: Option<String>,
    /// The chain's `subnet_url`.
    pub url: Option<String>,
    /// The Discord link.
    pub discord: Option<String>,
    /// The description.
    pub description: Option<String>,
    /// The logo link.
    pub logo_url: Option<String>,
    /// Free-form additional text.
    pub additional: Option<String>,
}
