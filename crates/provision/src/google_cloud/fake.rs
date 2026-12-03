//! Cloud Storage's buckets, their IAM policies and objects, and IAM's service accounts, held in
//! memory behind the SDKs' stubs, as the APIs answer: what a test's project holds, and each call
//! it was made, in order.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use google_cloud_gax::error::Error;
use google_cloud_gax::error::rpc::{Code, Status};
use google_cloud_gax::options::RequestOptions;
use google_cloud_gax::response::Response;
use google_cloud_iam_admin_v1::model as iam;
use google_cloud_iam_v1::model::{Binding, GetIamPolicyRequest, Policy, SetIamPolicyRequest};
use google_cloud_storage::model::{
    Bucket, CreateBucketRequest, DeleteBucketRequest, DeleteObjectRequest, ListBucketsRequest,
    ListBucketsResponse, ListObjectsRequest, ListObjectsResponse, Object, UpdateBucketRequest,
};

use super::Clients;

type Result<T> = google_cloud_gax::Result<Response<T>>;

/// What the project holds, and the calls made of it.
#[derive(Debug, Default)]
pub(crate) struct Held {
    /// The buckets, by name.
    pub(crate) buckets: BTreeMap<String, Bucket>,
    /// Each bucket's policy, by its name.
    pub(crate) policies: BTreeMap<String, Policy>,
    /// Each bucket's objects, every version, by its name.
    pub(crate) objects: BTreeMap<String, Vec<Object>>,
    /// The service accounts.
    pub(crate) accounts: Vec<iam::ServiceAccount>,
    /// How many writes of a policy are refused as naming a service account IAM does not yet show.
    pub(crate) unseen: u32,
    /// The refusal of the next creation of a bucket.
    pub(crate) refused: Option<Status>,
    /// Each call, its method and its resource's name.
    pub(crate) calls: Vec<String>,
}

/// A project of Cloud Storage and IAM in memory. A bucket is created with the binding of the
/// role `roles/storage.legacyBucketOwner` to the project's owners, as Cloud Storage creates one.
#[derive(Debug, Default, Clone)]
pub(crate) struct Project(Arc<Mutex<Held>>);

/// Returns the name of the bucket `path`, `projects/_/buckets/<name>`, names.
fn bucket(path: &str) -> String {
    super::last(path).to_owned()
}

/// Returns the error Google answers of `code` with `message`.
fn error(code: Code, message: impl Into<String>) -> Error {
    Error::service(Status::default().set_code(code).set_message(message))
}

impl Project {
    /// Returns what the project holds.
    pub(crate) fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().expect("a test's project is never poisoned")
    }

    /// Returns the clients of the project, whose uploads go to Cloud Storage's JSON API at
    /// `upload`.
    pub(crate) async fn clients(&self, upload: &str) -> Clients {
        let storage = google_cloud_storage::client::Storage::builder()
            .with_endpoint(upload)
            .with_credentials(google_cloud_auth::credentials::anonymous::Builder::new().build())
            .build()
            .await
            .expect("a storage client");
        Clients {
            control: google_cloud_storage::client::StorageControl::from_stub(self.clone()),
            storage,
            iam: google_cloud_iam_admin_v1::client::Iam::from_stub(self.clone()),
        }
    }

    /// Records the call `call`, and returns what the project holds.
    fn call(&self, call: String) -> MutexGuard<'_, Held> {
        let mut held = self.held();
        held.calls.push(call);
        held
    }
}

impl google_cloud_storage::stub::StorageControl for Project {
    async fn list_buckets(
        &self,
        _: ListBucketsRequest,
        _: RequestOptions,
    ) -> Result<ListBucketsResponse> {
        let held = self.call(String::from("list_buckets"));
        let buckets = held.buckets.values().cloned();
        Ok(Response::from(
            ListBucketsResponse::new().set_buckets(buckets),
        ))
    }

    async fn create_bucket(
        &self,
        request: CreateBucketRequest,
        _: RequestOptions,
    ) -> Result<Bucket> {
        let name = request.bucket_id;
        let mut held = self.call(format!("create_bucket {name}"));
        if let Some(refused) = held.refused.take() {
            return Err(Error::service(refused));
        }
        if held.buckets.contains_key(&name) {
            return Err(error(
                Code::AlreadyExists,
                format!("bucket `{name}` exists"),
            ));
        }
        let bucket = request.bucket.unwrap_or_default();
        let location = bucket.location.to_uppercase();
        let bucket = (bucket.set_name(super::storage::path(&name)))
            .set_bucket_id(&name)
            .set_location(location);
        held.buckets.insert(name.clone(), bucket.clone());
        let owner = Binding::new()
            .set_role("roles/storage.legacyBucketOwner")
            .set_members([format!("projectOwner:{}", super::last(&bucket.project))]);
        let policy =
            (Policy::new().set_etag(bytes::Bytes::from_static(b"1"))).set_bindings([owner]);
        held.policies.insert(name, policy);
        Ok(Response::from(bucket))
    }

    async fn update_bucket(
        &self,
        request: UpdateBucketRequest,
        _: RequestOptions,
    ) -> Result<Bucket> {
        let update = request.bucket.unwrap_or_default();
        let name = bucket(&update.name);
        let mut held = self.call(format!("update_bucket {name}"));
        let Some(bucket) = held.buckets.get_mut(&name) else {
            return Err(error(Code::NotFound, format!("bucket `{name}` not found")));
        };
        bucket.soft_delete_policy = update.soft_delete_policy;
        Ok(Response::from(bucket.clone()))
    }

    async fn delete_bucket(&self, request: DeleteBucketRequest, _: RequestOptions) -> Result<()> {
        let name = bucket(&request.name);
        let mut held = self.call(format!("delete_bucket {name}"));
        if held
            .objects
            .get(&name)
            .is_some_and(|objects| !objects.is_empty())
        {
            return Err(error(
                Code::FailedPrecondition,
                format!("bucket `{name}` is not empty"),
            ));
        }
        match held.buckets.remove(&name) {
            Some(_) => Ok(Response::from(())),
            None => Err(error(Code::NotFound, format!("bucket `{name}` not found"))),
        }
    }

    async fn list_objects(
        &self,
        request: ListObjectsRequest,
        _: RequestOptions,
    ) -> Result<ListObjectsResponse> {
        let name = bucket(&request.parent);
        let held = self.call(format!("list_objects {name} {}", request.prefix));
        let objects = (held.objects.get(&name).into_iter().flatten())
            .filter(|object| object.name.starts_with(&request.prefix))
            .cloned();
        Ok(Response::from(
            ListObjectsResponse::new().set_objects(objects),
        ))
    }

    async fn delete_object(&self, request: DeleteObjectRequest, _: RequestOptions) -> Result<()> {
        let name = bucket(&request.bucket);
        let (object, generation) = (request.object, request.generation);
        let mut held = self.call(format!("delete_object {name} {object} {generation}"));
        let objects = held.objects.entry(name).or_default();
        let before = objects.len();
        objects.retain(|held| held.name != object || held.generation != generation);
        match objects.len() < before {
            true => Ok(Response::from(())),
            false => Err(error(
                Code::NotFound,
                format!("object `{object}` not found"),
            )),
        }
    }

    async fn get_iam_policy(
        &self,
        request: GetIamPolicyRequest,
        _: RequestOptions,
    ) -> Result<Policy> {
        let name = bucket(&request.resource);
        let held = self.call(format!("get_iam_policy {name}"));
        match held.policies.get(&name) {
            Some(policy) => Ok(Response::from(policy.clone())),
            None => Err(error(Code::NotFound, format!("bucket `{name}` not found"))),
        }
    }

    async fn set_iam_policy(
        &self,
        request: SetIamPolicyRequest,
        _: RequestOptions,
    ) -> Result<Policy> {
        let name = bucket(&request.resource);
        let mut held = self.call(format!("set_iam_policy {name}"));
        let policy = request.policy.unwrap_or_default();
        if held.unseen > 0 {
            held.unseen -= 1;
            let members = policy.bindings.iter().flat_map(|binding| &binding.members);
            let account = members
                .filter_map(|member| member.strip_prefix("serviceAccount:"))
                .next()
                .unwrap_or_default();
            return Err(error(
                Code::InvalidArgument,
                format!("Service account {account} does not exist."),
            ));
        }
        let Some(held_policy) = held.policies.get_mut(&name) else {
            return Err(error(Code::NotFound, format!("bucket `{name}` not found")));
        };
        if policy.etag != held_policy.etag {
            return Err(error(
                Code::Aborted,
                "the policy's etag is not the held one's",
            ));
        }
        let mut etag = held_policy.etag.to_vec();
        etag.push(b'1');
        *held_policy = policy.set_etag(bytes::Bytes::from(etag));
        Ok(Response::from(held_policy.clone()))
    }
}

impl google_cloud_iam_admin_v1::stub::Iam for Project {
    async fn list_service_accounts(
        &self,
        _: iam::ListServiceAccountsRequest,
        _: RequestOptions,
    ) -> Result<iam::ListServiceAccountsResponse> {
        let held = self.call(String::from("list_service_accounts"));
        let accounts = held.accounts.iter().cloned();
        Ok(Response::from(
            iam::ListServiceAccountsResponse::new().set_accounts(accounts),
        ))
    }

    async fn create_service_account(
        &self,
        request: iam::CreateServiceAccountRequest,
        _: RequestOptions,
    ) -> Result<iam::ServiceAccount> {
        let project = super::last(&request.name).to_owned();
        let email = format!("{}@{project}.iam.gserviceaccount.com", request.account_id);
        let mut held = self.call(format!("create_service_account {email}"));
        let account = (request.service_account.unwrap_or_default()).set_email(email);
        held.accounts.push(account.clone());
        Ok(Response::from(account))
    }

    async fn delete_service_account(
        &self,
        request: iam::DeleteServiceAccountRequest,
        _: RequestOptions,
    ) -> Result<()> {
        let email = super::last(&request.name).to_owned();
        let mut held = self.call(format!("delete_service_account {email}"));
        let before = held.accounts.len();
        held.accounts.retain(|account| account.email != email);
        match held.accounts.len() < before {
            true => Ok(Response::from(())),
            false => Err(error(Code::NotFound, format!("`{email}` not found"))),
        }
    }
}
